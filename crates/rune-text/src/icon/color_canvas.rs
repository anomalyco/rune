#![forbid(unsafe_code)]
//! Synchronous browser Canvas 2D rasterizer for restricted colour SVG icons when `rune-text` is
//! built on browser `wasm32` without the `svg` (`resvg`) feature.
//!
//! Splits compilation from execution so the pure-Rust SVG draw-op compiler (shapes, paths,
//! groups, transforms, inline `style`, `currentColor`, `stroke_scale`, `non-scaling-stroke`,
//! `fill-rule`, opacities, dashes, `<clipPath>` / silhouette `<mask>`, `<defs>` gradients, and
//! acyclic `<use>` references) is unit-tested natively while browser `wasm32` executes the
//! compiled [`ColorIconPlan`] synchronously on a cached Canvas 2D (`OffscreenCanvas` with
//! `HTMLCanvasElement` fallback) using native `Path2D`.

mod css_color;
mod defs;
mod geom;
#[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser", not(feature = "svg")))]
mod web;

use zeno::Transform;

use self::defs::{Defs, collect_defs, resolve_paint, transform_paint_by};
use self::geom::{ClipResolve, group_bbox_in_rest, resolve_clip_ref, shape_path, transform_path_d};
use super::clip;
use super::convex;
use super::dash;
use super::dynamic::IconData;
use super::{NON_RENDERING, attr, ctm_is_safe, num, opacity, then, transform};

/// Maximum device-pixel icon side accepted by the browser Canvas 2D colour icon path.
const MAX_COLOR_ICON_PX: u32 = 4096;
/// Maximum icon SVG markup length accepted by the browser Canvas 2D colour icon path.
const MAX_BODY_BYTES: usize = 256 * 1024;
/// Maximum XML tags processed in one icon pass.
const MAX_ELEMENTS: usize = 1024;
/// Maximum nested group depth.
const MAX_DEPTH: usize = 64;
/// Maximum nested `<use>` expansion depth (acyclic guard).
const MAX_USE_DEPTH: usize = 4;
/// Maximum nested clip/mask layers applied to a single draw op.
const MAX_CLIP_DEPTH: usize = 8;
/// Maximum SVG `d` path length accepted for a single shape.
const MAX_PATH_BYTES: usize = 128 * 1024;

#[derive(Clone, Debug, PartialEq)]
pub(super) struct ColorIconPlan {
    pub(super) px: u32,
    pub(super) ops: Vec<DrawOp>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct ClipOp {
    pub(super) path: String,
    pub(super) rule: FillRule,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct DrawOp {
    pub(super) path: String,
    pub(super) ctm: [f64; 6],
    pub(super) clips: Vec<ClipOp>,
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
    /// When `vector-effect="non-scaling-stroke"` is active, holds the path pre-transformed into
    /// device pixels so Canvas 2D strokes it under an identity transform at unscaled `width`.
    pub(super) non_scaling_path: Option<String>,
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
    clips: Vec<ClipOp>,
}

struct WalkCtx<'a> {
    defs: &'a Defs<'a>,
    vb: [f32; 4],
    vb_diag: f32,
    current: &'a str,
    stroke_scale: f32,
    elements: usize,
    ops: Vec<DrawOp>,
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
    let defs = collect_defs(icon.body, current);
    let root = Scope {
        ctm: root_ctm,
        paints: true,
        visible: true,
        opacity: 1.0,
        group: None,
        clips: Vec::new(),
    };
    let mut scopes: Vec<Scope<'_>> = Vec::new();
    let mut active_uses: Vec<&str> = Vec::new();
    let mut ctx = WalkCtx {
        defs: &defs,
        vb,
        vb_diag: dash::view_box_diagonal(vb),
        current,
        stroke_scale,
        elements: 0,
        ops: Vec::new(),
    };

    walk_markup(icon.body, &root, &mut scopes, &mut active_uses, 0, &mut ctx);
    (!ctx.ops.is_empty()).then_some(ColorIconPlan { px, ops: ctx.ops })
}

fn walk_markup<'a>(
    markup: &'a str,
    root: &Scope<'a>,
    scopes: &mut Vec<Scope<'a>>,
    active_uses: &mut Vec<&'a str>,
    use_depth: usize,
    ctx: &mut WalkCtx<'a>,
) {
    let base_depth = scopes.len();
    let mut rest = markup;

    while let Some(el) = clip::next_tag(&mut rest) {
        if el.starts_with("</") {
            if scopes.len() > base_depth {
                scopes.pop();
            }
            continue;
        }
        ctx.elements += 1;
        if ctx.elements > MAX_ELEMENTS || scopes.len() >= MAX_DEPTH {
            break;
        }
        let tag = tag_name(el);
        let open = !el.ends_with('/');
        let up = scopes.last().unwrap_or(root);
        let ctm = attr(el, "transform").map_or(up.ctm, |t| then(transform(t), up.ctm));
        let display_none = elem_prop(el, "display").is_some_and(|v| v.eq_ignore_ascii_case("none"));
        let mut paints =
            up.paints && ctm_is_safe(ctm) && !display_none && !NON_RENDERING.contains(&tag);
        let visible = match elem_prop(el, "visibility") {
            Some(v) if v.eq_ignore_ascii_case("hidden") || v.eq_ignore_ascii_case("collapse") => {
                false
            }
            Some(v) if v.eq_ignore_ascii_case("visible") => true,
            _ => up.visible,
        };
        let alpha = up.opacity * safe_opacity(elem_prop(el, "opacity"));

        if tag == "g" || tag == "a" || tag == "svg" {
            if open {
                let mut clips = up.clips.clone();
                if paints {
                    let bbox_fn = || group_bbox_in_rest(rest);
                    if !append_element_clips(el, ctx.defs, ctm, &bbox_fn, &mut clips) {
                        paints = false;
                    }
                }
                scopes.push(Scope {
                    ctm,
                    paints,
                    visible,
                    opacity: alpha,
                    group: Some(el),
                    clips,
                });
            }
            continue;
        }

        if tag == "use" {
            let mut use_clips = up.clips.clone();
            let ux = num(el, "x");
            let uy = num(el, "y");
            let use_ctm = if ux.is_finite() && uy.is_finite() && (ux != 0.0 || uy != 0.0) {
                then(Transform::translation(ux, uy), ctm)
            } else {
                ctm
            };
            if paints && ctm_is_safe(use_ctm) && alpha > 0.0 {
                if let Some(target_id) = href_id(el)
                    && use_depth < MAX_USE_DEPTH
                    && !active_uses.contains(&target_id)
                    && let Some(&target_slice) = ctx.defs.targets.get(target_id)
                {
                    let bbox_fn = || group_bbox_in_rest(target_slice);
                    if append_element_clips(el, ctx.defs, use_ctm, &bbox_fn, &mut use_clips) {
                        scopes.push(Scope {
                            ctm: use_ctm,
                            paints: true,
                            visible,
                            opacity: alpha,
                            group: Some(el),
                            clips: use_clips,
                        });
                        active_uses.push(target_id);
                        walk_markup(target_slice, root, scopes, active_uses, use_depth + 1, ctx);
                        active_uses.pop();
                        scopes.pop();
                    }
                }
            }
            if open {
                scopes.push(Scope {
                    ctm,
                    paints: false,
                    visible: false,
                    opacity: alpha,
                    group: None,
                    clips: Vec::new(),
                });
            }
            continue;
        }

        let inherited_clips = up.clips.clone();
        if open {
            scopes.push(Scope {
                ctm,
                paints: false,
                visible: false,
                opacity: alpha,
                group: None,
                clips: Vec::new(),
            });
        }
        if !paints || !visible || alpha <= 0.0 {
            continue;
        }

        if let Some(op) = build_draw_op(el, scopes, inherited_clips, ctm, alpha, ctx) {
            ctx.ops.push(op);
        }
    }

    scopes.truncate(base_depth);
}

fn append_element_clips(
    el: &str,
    defs: &Defs<'_>,
    ctm: Transform,
    bbox_t: &dyn Fn() -> Option<Transform>,
    out: &mut Vec<ClipOp>,
) -> bool {
    for (attr_name, is_mask) in [("clip-path", false), ("mask", true)] {
        let Some(raw) = elem_prop(el, attr_name) else {
            continue;
        };
        if out.len() >= MAX_CLIP_DEPTH {
            // Never leak unclipped pixels if nesting exceeds MAX_CLIP_DEPTH.
            return false;
        }
        match resolve_clip_ref(raw, is_mask, defs, ctm, bbox_t) {
            ClipResolve::Unresolved => {}
            ClipResolve::Empty => return false,
            ClipResolve::Clip(clip_op) => out.push(clip_op),
        }
    }
    true
}

fn safe_opacity(v: Option<&str>) -> f32 {
    let raw = opacity(v);
    if raw.is_finite() {
        raw.clamp(0.0, 1.0)
    } else {
        1.0
    }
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

fn inherited_prop<'a>(el: &'a str, scopes: &[Scope<'a>], name: &str) -> Option<&'a str> {
    let clean = |v: &'a str| {
        let t = v.trim();
        (!t.is_empty() && !t.eq_ignore_ascii_case("inherit")).then_some(t)
    };
    if let Some(v) = elem_prop(el, name).and_then(clean) {
        return Some(v);
    }
    scopes
        .iter()
        .rev()
        .filter_map(|sc| sc.group)
        .find_map(|g| elem_prop(g, name).and_then(clean))
}

fn build_draw_op(
    el: &str,
    scopes: &[Scope<'_>],
    mut clips: Vec<ClipOp>,
    ctm: Transform,
    alpha: f32,
    ctx: &WalkCtx<'_>,
) -> Option<DrawOp> {
    let path = shape_path(el)?;
    if path.is_empty() || path.len() > MAX_PATH_BYTES {
        return None;
    }

    let bbox_fn = || {
        let parsed = convex::parse(&path);
        clip::shape_bbox(el, &parsed).and_then(|b| b.to_transform())
    };
    if !append_element_clips(el, ctx.defs, ctm, &bbox_fn, &mut clips) {
        return None;
    }

    let tag = tag_name(el);
    let fill_raw = inherited_prop(el, scopes, "fill").unwrap_or("#000000");
    let fill_alpha = f64::from(alpha * safe_opacity(inherited_prop(el, scopes, "fill-opacity")));
    let fill = if tag != "line" && fill_alpha > 0.0 {
        resolve_paint(fill_raw, el, &path, ctx.defs, ctx.vb, ctx.current).map(|paint| {
            let rule = match inherited_prop(el, scopes, "fill-rule") {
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

    let stroke_raw = inherited_prop(el, scopes, "stroke");
    let stroke_alpha =
        f64::from(alpha * safe_opacity(inherited_prop(el, scopes, "stroke-opacity")));
    let stroke = if let Some(s_raw) = stroke_raw
        && stroke_alpha > 0.0
    {
        let raw_w = inherited_prop(el, scopes, "stroke-width")
            .and_then(|v| v.trim_end_matches("px").parse::<f32>().ok())
            .filter(|v| v.is_finite())
            .unwrap_or(1.0);
        let non_scaling = elem_prop(el, "vector-effect")
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("non-scaling-stroke"));
        let w = if non_scaling {
            raw_w
        } else {
            raw_w * ctx.stroke_scale
        };
        if w.is_finite() && w > 0.0 {
            resolve_paint(s_raw, el, &path, ctx.defs, ctx.vb, ctx.current).and_then(|paint| {
                let (paint, non_scaling_path) = if non_scaling {
                    let ns_path = transform_path_d(&path, ctm)?;
                    let ns_paint = transform_paint_by(paint, ctm)?;
                    (ns_paint, Some(ns_path))
                } else {
                    (paint, None)
                };
                let cap = match inherited_prop(el, scopes, "stroke-linecap") {
                    Some(v) if v.eq_ignore_ascii_case("round") => LineCap::Round,
                    Some(v) if v.eq_ignore_ascii_case("square") => LineCap::Square,
                    _ => LineCap::Butt,
                };
                let join = match inherited_prop(el, scopes, "stroke-linejoin") {
                    Some(v) if v.eq_ignore_ascii_case("round") => LineJoin::Round,
                    Some(v) if v.eq_ignore_ascii_case("bevel") => LineJoin::Bevel,
                    _ => LineJoin::Miter,
                };
                let miter_limit = inherited_prop(el, scopes, "stroke-miterlimit")
                    .and_then(|v| v.parse::<f64>().ok())
                    .filter(|v| v.is_finite() && *v > 0.0)
                    .unwrap_or(4.0);
                let dash_arr = inherited_prop(el, scopes, "stroke-dasharray")
                    .and_then(|v| dash::parse_dash_array(v, ctx.vb_diag, false))
                    .filter(|arr| !arr.is_none());
                let (dash_vec, dash_offset) = match dash_arr {
                    Some(arr) => {
                        let off = inherited_prop(el, scopes, "stroke-dashoffset")
                            .and_then(|v| dash::parse_dash_len(v, ctx.vb_diag, true))
                            .unwrap_or(0.0);
                        (
                            arr.as_slice().iter().map(|&v| f64::from(v)).collect(),
                            f64::from(off),
                        )
                    }
                    None => (Vec::new(), 0.0),
                };
                Some(StrokeOp {
                    paint,
                    width: f64::from(w),
                    cap,
                    join,
                    miter_limit,
                    dash: dash_vec,
                    dash_offset,
                    alpha: stroke_alpha,
                    non_scaling_path,
                })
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
        clips,
        fill,
        stroke,
    })
}

#[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser", not(feature = "svg")))]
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
