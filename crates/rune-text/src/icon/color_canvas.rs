#![forbid(unsafe_code)]
//! Synchronous browser Canvas 2D rasterizer for restricted colour SVG icons when `rune-text` is
//! built on browser `wasm32` without the `svg` (`resvg`) feature.
//!
//! Splits compilation from execution so the pure-Rust SVG draw-op compiler (shapes, paths,
//! groups, transforms, inline `style`, `currentColor`, `stroke_scale`, `fill-rule`, opacities,
//! dashes, `<defs>` gradients, and non-recursive `<use>` references) is unit-tested natively
//! while browser `wasm32` executes the compiled [`ColorIconPlan`] synchronously on a cached
//! Canvas 2D (`OffscreenCanvas` with `HTMLCanvasElement` fallback) using native `Path2D`.

mod defs;
#[cfg(all(target_arch = "wasm32", target_os = "unknown", not(feature = "svg")))]
mod web;

use zeno::Transform;

use self::defs::{Defs, collect_defs, resolve_paint};
use super::clip;
use super::dash;
use super::dynamic::IconData;
use super::{NON_RENDERING, attr, ctm_is_safe, element_path, num, opacity, then, transform};

/// Maximum device-pixel icon side accepted by the browser Canvas 2D colour icon path.
const MAX_COLOR_ICON_PX: u32 = 4096;
/// Maximum icon SVG markup length accepted by the browser Canvas 2D colour icon path.
const MAX_BODY_BYTES: usize = 256 * 1024;
/// Maximum XML tags processed in one icon pass.
const MAX_ELEMENTS: usize = 1024;
/// Maximum nested group depth.
const MAX_DEPTH: usize = 64;
/// Maximum SVG `d` path length accepted for a single shape.
const MAX_PATH_BYTES: usize = 128 * 1024;

#[derive(Clone, Debug, PartialEq)]
pub(super) struct ColorIconPlan {
    pub(super) px: u32,
    pub(super) ops: Vec<DrawOp>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct DrawOp {
    pub(super) path: String,
    pub(super) ctm: [f64; 6],
    pub(super) fill: Option<FillOp>,
    pub(super) stroke: Option<StrokeOp>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct FillOp {
    pub(super) paint: PaintStyle,
    pub(super) rule: FillRule,
    pub(super) alpha: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct StrokeOp {
    pub(super) paint: PaintStyle,
    pub(super) width: f64,
    pub(super) cap: LineCap,
    pub(super) join: LineJoin,
    pub(super) miter_limit: f64,
    pub(super) dash: Vec<f64>,
    pub(super) dash_offset: f64,
    pub(super) alpha: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FillRule {
    NonZero,
    EvenOdd,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LineCap {
    Butt,
    Round,
    Square,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LineJoin {
    Miter,
    Round,
    Bevel,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum PaintStyle {
    Color(String),
    LinearGradient(LinearGradientOp),
    RadialGradient(RadialGradientOp),
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct GradientStop {
    pub(super) offset: f32,
    pub(super) color: String,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct LinearGradientOp {
    pub(super) x0: f64,
    pub(super) y0: f64,
    pub(super) x1: f64,
    pub(super) y1: f64,
    pub(super) stops: Vec<GradientStop>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct RadialGradientOp {
    pub(super) x0: f64,
    pub(super) y0: f64,
    pub(super) r0: f64,
    pub(super) x1: f64,
    pub(super) y1: f64,
    pub(super) r1: f64,
    pub(super) stops: Vec<GradientStop>,
}

struct Scope<'a> {
    ctm: Transform,
    paints: bool,
    visible: bool,
    opacity: f32,
    group: Option<&'a str>,
}

/// Compiles a restricted colour SVG icon into ordered Canvas 2D [`DrawOp`]s fitted into a square
/// `px × px` box using `viewBox` (`preserveAspectRatio="xMidYMid meet"`).
pub(super) fn compile_color_icon(
    icon: IconData<'_>,
    px: u32,
    current: &str,
    stroke_scale: f32,
) -> Option<ColorIconPlan> {
    if px == 0 || px > MAX_COLOR_ICON_PX || icon.body.len() > MAX_BODY_BYTES {
        return None;
    }
    let vb = icon.view_box()?;
    let root_ctm = super::view_box::transform(vb, px as f32);
    if !ctm_is_safe(root_ctm) {
        return None;
    }
    let stroke_scale = if stroke_scale.is_finite() && stroke_scale > 0.0 {
        stroke_scale
    } else {
        1.0
    };
    let vb_diag = dash::view_box_diagonal(vb);
    let defs = collect_defs(icon.body, current);
    let root = Scope {
        ctm: root_ctm,
        paints: true,
        visible: true,
        opacity: 1.0,
        group: None,
    };
    let mut scopes: Vec<Scope<'_>> = Vec::new();
    let mut ops: Vec<DrawOp> = Vec::new();
    let mut elements = 0usize;
    let mut rest = icon.body;

    while let Some(el) = clip::next_tag(&mut rest) {
        if el.starts_with("</") {
            scopes.pop();
            continue;
        }
        elements += 1;
        if elements > MAX_ELEMENTS || scopes.len() >= MAX_DEPTH {
            break;
        }
        let tag = tag_name(el);
        let open = !el.ends_with('/');
        let up = scopes.last().unwrap_or(&root);
        let ctm = attr(el, "transform").map_or(up.ctm, |t| then(transform(t), up.ctm));
        let display_none = elem_prop(el, "display").is_some_and(|v| v.eq_ignore_ascii_case("none"));
        let paints =
            up.paints && ctm_is_safe(ctm) && !display_none && !NON_RENDERING.contains(&tag);
        let visible = match elem_prop(el, "visibility") {
            Some(v) if v.eq_ignore_ascii_case("hidden") || v.eq_ignore_ascii_case("collapse") => {
                false
            }
            Some(v) if v.eq_ignore_ascii_case("visible") => true,
            _ => up.visible,
        };
        let alpha = up.opacity * opacity(elem_prop(el, "opacity"));

        if tag == "g" || tag == "a" || tag == "svg" {
            if open {
                scopes.push(Scope {
                    ctm,
                    paints,
                    visible,
                    opacity: alpha,
                    group: Some(el),
                });
            }
            continue;
        }

        if open {
            scopes.push(Scope {
                ctm,
                paints: false,
                visible: false,
                opacity: alpha,
                group: None,
            });
        }
        if !paints || !visible || alpha <= 0.0 {
            continue;
        }

        if tag == "use" {
            if let Some(target_id) = href_id(el)
                && let Some(&target_el) = defs.shapes.get(target_id)
            {
                let ux = num(el, "x");
                let uy = num(el, "y");
                let use_ctm = if ux != 0.0 || uy != 0.0 {
                    then(Transform::translation(ux, uy), ctm)
                } else {
                    ctm
                };
                let target_ctm =
                    attr(target_el, "transform").map_or(use_ctm, |t| then(transform(t), use_ctm));
                if ctm_is_safe(target_ctm)
                    && let Some(op) = build_draw_op(
                        target_el,
                        Some(el),
                        &scopes,
                        &defs,
                        target_ctm,
                        alpha,
                        vb,
                        vb_diag,
                        current,
                        stroke_scale,
                    )
                {
                    ops.push(op);
                }
            }
            continue;
        }

        if let Some(op) = build_draw_op(
            el,
            None,
            &scopes,
            &defs,
            ctm,
            alpha,
            vb,
            vb_diag,
            current,
            stroke_scale,
        ) {
            ops.push(op);
        }
    }

    (!ops.is_empty()).then_some(ColorIconPlan { px, ops })
}

fn tag_name(el: &str) -> &str {
    el.trim_start_matches('<')
        .split_whitespace()
        .next()
        .unwrap_or("")
        .trim_end_matches('/')
}

fn href_id(el: &str) -> Option<&str> {
    attr(el, "href")
        .or_else(|| attr(el, "xlink:href"))
        .map(str::trim)
        .and_then(|v| v.strip_prefix('#'))
        .filter(|id| !id.is_empty())
}

fn is_shape_tag(tag: &str) -> bool {
    matches!(
        tag,
        "path" | "rect" | "circle" | "ellipse" | "line" | "polyline" | "polygon"
    )
}

/// Extracts the last CSS declaration matching `name` from an element's inline `style="..."`.
fn style_prop<'a>(el: &'a str, name: &str) -> Option<&'a str> {
    let style = attr(el, "style")?;
    let mut found = None;
    for decl in style.split(';') {
        let Some((k, v)) = decl.split_once(':') else {
            continue;
        };
        if k.trim().eq_ignore_ascii_case(name) {
            let v = v.trim();
            let v = v
                .strip_suffix("!important")
                .or_else(|| v.strip_suffix("!IMPORTANT"))
                .map_or(v, str::trim_end);
            found = Some(v);
        }
    }
    found
}

#[inline]
fn elem_prop<'a>(el: &'a str, name: &str) -> Option<&'a str> {
    style_prop(el, name).or_else(|| attr(el, name))
}

fn inherited_prop<'a>(
    el: &'a str,
    override_el: Option<&'a str>,
    scopes: &[Scope<'a>],
    name: &str,
) -> Option<&'a str> {
    let clean = |v: &'a str| {
        let t = v.trim();
        (!t.is_empty() && !t.eq_ignore_ascii_case("inherit")).then_some(t)
    };
    if let Some(v) = override_el.and_then(|o| elem_prop(o, name)).and_then(clean) {
        return Some(v);
    }
    if let Some(v) = elem_prop(el, name).and_then(clean) {
        return Some(v);
    }
    scopes
        .iter()
        .rev()
        .filter_map(|sc| sc.group)
        .find_map(|g| elem_prop(g, name).and_then(clean))
}

fn shape_path(el: &str) -> Option<String> {
    let tag = tag_name(el);
    match tag {
        "rect" => {
            let (x, y, w, h) = (
                num(el, "x"),
                num(el, "y"),
                num(el, "width"),
                num(el, "height"),
            );
            if !x.is_finite()
                || !y.is_finite()
                || !w.is_finite()
                || !h.is_finite()
                || w <= 0.0
                || h <= 0.0
            {
                return None;
            }
            let has_rx = attr(el, "rx").is_some();
            let has_ry = attr(el, "ry").is_some();
            let (mut rx, mut ry) = match (has_rx, has_ry) {
                (true, true) => (num(el, "rx"), num(el, "ry")),
                (true, false) => {
                    let r = num(el, "rx");
                    (r, r)
                }
                (false, true) => {
                    let r = num(el, "ry");
                    (r, r)
                }
                (false, false) => (0.0, 0.0),
            };
            rx = rx.clamp(0.0, w * 0.5);
            ry = ry.clamp(0.0, h * 0.5);
            if rx <= 0.0 || ry <= 0.0 {
                Some(format!("M{x} {y}h{w}v{h}h{}Z", -w))
            } else {
                Some(format!(
                    "M{} {y}h{}a{rx} {ry} 0 0 1 {rx} {ry}v{}a{rx} {ry} 0 0 1 {} {ry}h{}a{rx} {ry} 0 0 1 {} {}v{}a{rx} {ry} 0 0 1 {rx} {}Z",
                    x + rx,
                    w - 2.0 * rx,
                    h - 2.0 * ry,
                    -rx,
                    -(w - 2.0 * rx),
                    -rx,
                    -ry,
                    -(h - 2.0 * ry),
                    -ry,
                ))
            }
        }
        "circle" => {
            let r = num(el, "r");
            (r.is_finite() && r > 0.0)
                .then(|| element_path(el))
                .flatten()
        }
        "ellipse" => {
            let (rx, ry) = (num(el, "rx"), num(el, "ry"));
            (rx.is_finite() && ry.is_finite() && rx > 0.0 && ry > 0.0)
                .then(|| element_path(el))
                .flatten()
        }
        _ => element_path(el),
    }
}

fn build_draw_op(
    el: &str,
    override_el: Option<&str>,
    scopes: &[Scope<'_>],
    defs: &Defs<'_>,
    ctm: Transform,
    alpha: f32,
    vb: [f32; 4],
    vb_diag: f32,
    current: &str,
    stroke_scale: f32,
) -> Option<DrawOp> {
    let path = shape_path(el)?;
    if path.is_empty() || path.len() > MAX_PATH_BYTES {
        return None;
    }

    let tag = tag_name(el);
    let fill_raw = inherited_prop(el, override_el, scopes, "fill").unwrap_or("#000000");
    let fill_alpha =
        f64::from(alpha * opacity(inherited_prop(el, override_el, scopes, "fill-opacity")));
    let fill = if tag != "line" && fill_alpha > 0.0 {
        resolve_paint(fill_raw, el, &path, defs, vb, current).map(|paint| {
            let rule = match inherited_prop(el, override_el, scopes, "fill-rule") {
                Some(v) if v.eq_ignore_ascii_case("evenodd") => FillRule::EvenOdd,
                _ => FillRule::NonZero,
            };
            FillOp {
                paint,
                rule,
                alpha: fill_alpha,
            }
        })
    } else {
        None
    };

    let stroke_raw = inherited_prop(el, override_el, scopes, "stroke");
    let stroke_alpha =
        f64::from(alpha * opacity(inherited_prop(el, override_el, scopes, "stroke-opacity")));
    let stroke = if let Some(s_raw) = stroke_raw
        && stroke_alpha > 0.0
    {
        let raw_w = inherited_prop(el, override_el, scopes, "stroke-width")
            .and_then(|v| v.trim_end_matches("px").parse::<f32>().ok())
            .unwrap_or(1.0);
        let non_scaling = override_el
            .and_then(|o| elem_prop(o, "vector-effect"))
            .or_else(|| elem_prop(el, "vector-effect"))
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("non-scaling-stroke"));
        let w = if non_scaling {
            raw_w
        } else {
            raw_w * stroke_scale
        };
        if w.is_finite() && w > 0.0 {
            resolve_paint(s_raw, el, &path, defs, vb, current).map(|paint| {
                let cap = match inherited_prop(el, override_el, scopes, "stroke-linecap") {
                    Some(v) if v.eq_ignore_ascii_case("round") => LineCap::Round,
                    Some(v) if v.eq_ignore_ascii_case("square") => LineCap::Square,
                    _ => LineCap::Butt,
                };
                let join = match inherited_prop(el, override_el, scopes, "stroke-linejoin") {
                    Some(v) if v.eq_ignore_ascii_case("round") => LineJoin::Round,
                    Some(v) if v.eq_ignore_ascii_case("bevel") => LineJoin::Bevel,
                    _ => LineJoin::Miter,
                };
                let miter_limit = inherited_prop(el, override_el, scopes, "stroke-miterlimit")
                    .and_then(|v| v.parse::<f64>().ok())
                    .filter(|v| v.is_finite() && *v > 0.0)
                    .unwrap_or(4.0);
                let dash_arr = inherited_prop(el, override_el, scopes, "stroke-dasharray")
                    .and_then(|v| dash::parse_dash_array(v, vb_diag, false))
                    .filter(|arr| !arr.is_none());
                let (dash_vec, dash_offset) = match dash_arr {
                    Some(arr) => {
                        let off = inherited_prop(el, override_el, scopes, "stroke-dashoffset")
                            .and_then(|v| dash::parse_dash_len(v, vb_diag, true))
                            .unwrap_or(0.0);
                        (
                            arr.as_slice().iter().map(|&v| f64::from(v)).collect(),
                            f64::from(off),
                        )
                    }
                    None => (Vec::new(), 0.0),
                };
                StrokeOp {
                    paint,
                    width: f64::from(w),
                    cap,
                    join,
                    miter_limit,
                    dash: dash_vec,
                    dash_offset,
                    alpha: stroke_alpha,
                }
            })
        } else {
            None
        }
    } else {
        None
    };

    if fill.is_none() && stroke.is_none() {
        return None;
    }

    Some(DrawOp {
        path,
        ctm: [
            f64::from(ctm.xx),
            f64::from(ctm.xy),
            f64::from(ctm.yx),
            f64::from(ctm.yy),
            f64::from(ctm.x),
            f64::from(ctm.y),
        ],
        fill,
        stroke,
    })
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", not(feature = "svg")))]
pub(super) fn rasterize_web(
    icon: IconData<'_>,
    px: u32,
    current: &str,
    stroke_scale: f32,
) -> Option<Vec<u8>> {
    web::rasterize(icon, px, current, stroke_scale)
}

#[cfg(test)]
#[path = "color_canvas_tests.rs"]
mod tests;
