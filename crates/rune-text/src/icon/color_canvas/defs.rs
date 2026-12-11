#![forbid(unsafe_code)]
//! `<defs>` gradient, `<clipPath>`, silhouette `<mask>`, and `<use>` target collection plus CSS
//! colour (hex, `rgb`/`rgba`, named colours) and `url(#...)` paint resolution for
//! [`super::compile_color_icon`].

use std::collections::HashMap;
use zeno::Transform;

use super::css_color::{apply_stop_opacity, parse_css_rgba, parse_url_ref, resolve_color};
use super::{
    FillRule, GradientStop, LinearGradientOp, MAX_ELEMENTS, PaintStyle, RadialGradientOp,
    elem_prop, href_id, is_shape_tag, safe_opacity, tag_name,
};
use crate::icon::{attr, clip, convex, ctm_is_safe, then, transform};

/// Maximum `<defs>` gradients, clips, masks, or reusable targets collected from one icon.
const MAX_DEFS: usize = 64;
/// Maximum `<stop>` entries collected for a single gradient.
const MAX_STOPS: usize = 32;
/// Maximum shapes collected inside a single `<clipPath>` or `<mask>`.
const MAX_CLIP_SHAPES: usize = 32;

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

pub(super) struct ClipShapeDef<'a> {
    pub(super) el: &'a str,
    pub(super) transform: Option<Transform>,
    pub(super) rule: FillRule,
}

pub(super) struct ClipDef<'a> {
    pub(super) object_bbox: bool,
    pub(super) transform: Option<Transform>,
    pub(super) shapes: Vec<ClipShapeDef<'a>>,
}

pub(super) struct Defs<'a> {
    gradients: HashMap<&'a str, GradientDef<'a>>,
    pub(super) clips: HashMap<&'a str, ClipDef<'a>>,
    pub(super) masks: HashMap<&'a str, ClipDef<'a>>,
    /// Exact markup slices for `<g id="...">...</g>` and shape elements inside `<defs>`.
    pub(super) targets: HashMap<&'a str, &'a str>,
}

struct ActiveClip<'a> {
    id: &'a str,
    is_mask: bool,
    group_stack: Vec<Transform>,
}

struct PendingTarget<'a> {
    id: &'a str,
    tag: &'a str,
    start: usize,
    depth: usize,
}

pub(super) fn collect_defs<'a>(body: &'a str, current: &str) -> Defs<'a> {
    let mut gradients: HashMap<&'a str, GradientDef<'a>> = HashMap::new();
    let mut clips: HashMap<&'a str, ClipDef<'a>> = HashMap::new();
    let mut masks: HashMap<&'a str, ClipDef<'a>> = HashMap::new();
    let mut targets: HashMap<&'a str, &'a str> = HashMap::new();
    let mut active_grad: Option<&'a str> = None;
    let mut active_clip: Option<ActiveClip<'a>> = None;
    let mut pending_targets: Vec<PendingTarget<'a>> = Vec::new();
    let mut in_defs = 0usize;
    let mut elements = 0usize;
    let mut rest = body;

    while let Some(el) = clip::next_tag(&mut rest) {
        let tag_end = body.len() - rest.len();
        // `el` starts with `<` and ends immediately before `>`; `tag_end` is immediately after `>`.
        let tag_start = tag_end.saturating_sub(el.len() + 1);
        elements += 1;
        if elements > MAX_ELEMENTS {
            break;
        }
        if el.starts_with("</") {
            let close = el.trim_start_matches("</").trim();
            let mut idx = pending_targets.len();
            while idx > 0 {
                idx -= 1;
                if close == pending_targets[idx].tag {
                    pending_targets[idx].depth = pending_targets[idx].depth.saturating_sub(1);
                    if pending_targets[idx].depth == 0 {
                        let finished = pending_targets.remove(idx);
                        if targets.len() < MAX_DEFS && finished.start < tag_end {
                            targets.insert(finished.id, &body[finished.start..tag_end]);
                        }
                    }
                }
            }
            if let Some(ac) = active_clip.as_mut() {
                if (!ac.is_mask && close == "clipPath") || (ac.is_mask && close == "mask") {
                    active_clip = None;
                } else if close == "g" || close == "a" {
                    ac.group_stack.pop();
                }
            }
            if close == "defs" {
                in_defs = in_defs.saturating_sub(1);
            } else if close == "linearGradient" || close == "radialGradient" {
                active_grad = None;
            }
            continue;
        }
        let tag = tag_name(el);
        let open = !el.ends_with('/');

        if open {
            for pt in &mut pending_targets {
                if tag == pt.tag {
                    pt.depth += 1;
                }
            }
        }

        if let Some(ac) = active_clip.as_mut() {
            let parent_t = ac
                .group_stack
                .last()
                .copied()
                .unwrap_or(Transform::IDENTITY);
            let el_t = attr(el, "transform")
                .map(transform)
                .filter(|&t| ctm_is_safe(t));
            let combined_t = el_t.map_or(parent_t, |t| then(t, parent_t));
            if tag == "g" || tag == "a" {
                if open {
                    ac.group_stack.push(combined_t);
                }
                continue;
            }
            if is_shape_tag(tag) || tag == "use" {
                let hidden = elem_prop(el, "display")
                    .is_some_and(|v| v.eq_ignore_ascii_case("none"))
                    || elem_prop(el, "visibility").is_some_and(|v| {
                        v.eq_ignore_ascii_case("hidden") || v.eq_ignore_ascii_case("collapse")
                    });
                let mask_black = ac.is_mask && is_mask_opaque_black(el);
                if !hidden && !mask_black {
                    let map = if ac.is_mask { &mut masks } else { &mut clips };
                    if let Some(def) = map.get_mut(ac.id)
                        && def.shapes.len() < MAX_CLIP_SHAPES
                    {
                        let rule_attr = if ac.is_mask { "fill-rule" } else { "clip-rule" };
                        let rule =
                            match elem_prop(el, rule_attr).or_else(|| elem_prop(el, "fill-rule")) {
                                Some(v) if v.eq_ignore_ascii_case("evenodd") => FillRule::EvenOdd,
                                _ => FillRule::NonZero,
                            };
                        let is_identity = combined_t.xx == 1.0
                            && combined_t.xy == 0.0
                            && combined_t.yx == 0.0
                            && combined_t.yy == 1.0
                            && combined_t.x == 0.0
                            && combined_t.y == 0.0;
                        let stored_t = (!is_identity).then_some(combined_t);
                        def.shapes.push(ClipShapeDef {
                            el,
                            transform: stored_t,
                            rule,
                        });
                    }
                }
            }
            continue;
        }

        match tag {
            "defs" => {
                if open {
                    in_defs += 1;
                }
            }
            "clipPath" => {
                if let Some(id) = attr(el, "id").map(str::trim).filter(|s| !s.is_empty())
                    && clips.len() < MAX_DEFS
                {
                    let object_bbox = attr(el, "clipPathUnits")
                        .map(str::trim)
                        .is_some_and(|u| u == "objectBoundingBox");
                    let clip_t = attr(el, "transform")
                        .map(transform)
                        .filter(|&t| ctm_is_safe(t));
                    clips.insert(
                        id,
                        ClipDef {
                            object_bbox,
                            transform: clip_t,
                            shapes: Vec::new(),
                        },
                    );
                    if open {
                        active_clip = Some(ActiveClip {
                            id,
                            is_mask: false,
                            group_stack: Vec::new(),
                        });
                    }
                }
            }
            "mask" => {
                if let Some(id) = attr(el, "id").map(str::trim).filter(|s| !s.is_empty())
                    && masks.len() < MAX_DEFS
                {
                    let object_bbox = attr(el, "maskContentUnits")
                        .map(str::trim)
                        .is_some_and(|u| u == "objectBoundingBox");
                    let mask_t = attr(el, "transform")
                        .map(transform)
                        .filter(|&t| ctm_is_safe(t));
                    masks.insert(
                        id,
                        ClipDef {
                            object_bbox,
                            transform: mask_t,
                            shapes: Vec::new(),
                        },
                    );
                    if open {
                        active_clip = Some(ActiveClip {
                            id,
                            is_mask: true,
                            group_stack: Vec::new(),
                        });
                    }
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
                        let stop_alpha = safe_opacity(elem_prop(el, "stop-opacity"));
                        let color = apply_stop_opacity(base_color, stop_alpha);
                        grad.stops.push(GradientStop { offset, color });
                    }
                }
            }
            _ if in_defs > 0 && (is_shape_tag(tag) || tag == "g") => {
                if let Some(id) = attr(el, "id").map(str::trim).filter(|s| !s.is_empty())
                    && targets.len() < MAX_DEFS
                {
                    if open {
                        pending_targets.push(PendingTarget {
                            id,
                            tag,
                            start: tag_start,
                            depth: 1,
                        });
                    } else if tag_start < tag_end {
                        targets.insert(id, &body[tag_start..tag_end]);
                    }
                }
            }
            _ => {}
        }
    }

    Defs {
        gradients,
        clips,
        masks,
        targets,
    }
}

fn is_mask_opaque_black(el: &str) -> bool {
    if safe_opacity(elem_prop(el, "fill-opacity")) <= 0.0
        || safe_opacity(elem_prop(el, "opacity")) <= 0.0
    {
        return true;
    }
    let Some(fill) = elem_prop(el, "fill").map(str::trim) else {
        return false;
    };
    if fill.eq_ignore_ascii_case("none") || fill.eq_ignore_ascii_case("transparent") {
        return true;
    }
    matches!(parse_css_rgba(fill), Some((0, 0, 0, _)))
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

#[inline]
fn apply_transform(t: Transform, x: f64, y: f64) -> (f64, f64) {
    (
        f64::from(t.xx) * x + f64::from(t.yx) * y + f64::from(t.x),
        f64::from(t.xy) * x + f64::from(t.yy) * y + f64::from(t.y),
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

/// Maps a resolved [`PaintStyle`]'s user-space gradient coordinates through `ctm` into device space
/// (used when `vector-effect="non-scaling-stroke"` resets the Canvas 2D transform to identity).
pub(super) fn transform_paint_by(paint: PaintStyle, ctm: Transform) -> Option<PaintStyle> {
    match paint {
        PaintStyle::Color(c) => Some(PaintStyle::Color(c)),
        PaintStyle::LinearGradient(g) => {
            let (x0, y0) = apply_transform(ctm, g.x0, g.y0);
            let (x1, y1) = apply_transform(ctm, g.x1, g.y1);
            (x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite()).then_some(
                PaintStyle::LinearGradient(LinearGradientOp {
                    x0,
                    y0,
                    x1,
                    y1,
                    stops: g.stops,
                }),
            )
        }
        PaintStyle::RadialGradient(g) => {
            let (x0, y0) = apply_transform(ctm, g.x0, g.y0);
            let (x1, y1) = apply_transform(ctm, g.x1, g.y1);
            let scale = 0.5
                * (f64::from(ctm.xx).hypot(f64::from(ctm.xy))
                    + f64::from(ctm.yx).hypot(f64::from(ctm.yy)));
            let r0 = g.r0 * scale;
            let r1 = g.r1 * scale;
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
                    stops: g.stops,
                }))
        }
    }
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
                let lx1 = f64::from(x1.resolve(grad.units, vb[0], vb[2]));
                let ly1 = f64::from(y1.resolve(grad.units, vb[1], vb[3]));
                let lx2 = f64::from(x2.resolve(grad.units, vb[0], vb[2]));
                let ly2 = f64::from(y2.resolve(grad.units, vb[1], vb[3]));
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
                let lcx = f64::from(cx.resolve(grad.units, vb[0], vb[2]));
                let lcy = f64::from(cy.resolve(grad.units, vb[1], vb[3]));
                let lfx = f64::from(fx.unwrap_or(cx).resolve(grad.units, vb[0], vb[2]));
                let lfy = f64::from(fy.unwrap_or(cy).resolve(grad.units, vb[1], vb[3]));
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
