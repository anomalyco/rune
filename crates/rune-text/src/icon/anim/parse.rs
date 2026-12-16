//! Bounded, pre-parsed monochrome SMIL SVG icon compiler.
//!
//! Enforces hard caps BEFORE allocating on every untrusted input dimension (body length, nesting
//! depth, element count, shape count, opacity-layer count, animation track count, path bytes &
//! commands, polyline points, keyframes, transform ops, clock ranges, and coordinate bounds).
//! Shared cap numbers are sourced directly from `rune_image::SvgLimits`.

use rune_svg::{Cap, Fill, Join, Transform};

use super::super::convex;
use super::super::dash::{self, DashArray, MAX_DASH_VAL};

mod keys;
mod scan;
mod track;

pub(super) use scan::rotate_transform;
use scan::{Tok, XmlScanner, find_attr, parse_bounded_numbers, parse_dim, parse_finite, parse_opacity_opt, parse_transform_bounded};
use track::parse_track;

/// Shared defence-in-depth caps sourced directly from `rune_image::SvgLimits`.
pub const MAX_SVG_BYTES: usize = rune_image::SvgLimits::MAX_SVG_BYTES;
pub const MAX_DEPTH: usize = rune_image::SvgLimits::MAX_DEPTH;
pub const MAX_ELEMENTS: usize = rune_image::SvgLimits::MAX_ELEMENTS;
pub const MAX_SHAPES: usize = rune_image::SvgLimits::MAX_SHAPES;
pub const MAX_LAYERS: usize = rune_image::SvgLimits::MAX_LAYERS;
pub const MAX_ANIMATIONS: usize = rune_image::SvgLimits::MAX_ANIMATIONS;
pub const MAX_PATH_BYTES: usize = rune_image::SvgLimits::MAX_PATH_BYTES;
pub const MAX_PATH_COMMANDS: usize = rune_image::SvgLimits::MAX_PATH_COMMANDS;
pub const MAX_POINTS_NUMBERS: usize = rune_image::SvgLimits::MAX_POINTS_NUMBERS;
pub const MAX_KEYFRAMES: usize = rune_image::SvgLimits::MAX_KEYFRAMES;
pub const MAX_TRANSFORM_OPS: usize = rune_image::SvgLimits::MAX_TRANSFORM_OPS;
pub const MIN_VIEW_DIM: f32 = rune_image::SvgLimits::MIN_VIEW_DIM;
pub const MAX_VIEW_DIM: f32 = rune_image::SvgLimits::MAX_VIEW_DIM;
pub const MIN_DUR_SECS: f32 = rune_image::SvgLimits::MIN_DUR_SECS;
pub const MAX_CLOCK_SECS: f32 = rune_image::SvgLimits::MAX_CLOCK_SECS;
pub const MAX_REPEAT_COUNT: f32 = rune_image::SvgLimits::MAX_REPEAT_COUNT;
pub const MAX_COORD: f32 = rune_image::SvgLimits::MAX_COORD;
pub const MAX_STROKE_WIDTH: f32 = rune_image::SvgLimits::MAX_STROKE_WIDTH;
pub const MAX_SCALE: f32 = rune_image::SvgLimits::MAX_SCALE;
pub const MAX_SKEW_DEG: f32 = rune_image::SvgLimits::MAX_SKEW_DEG;
pub const MIN_SPLINE_Y: f32 = rune_image::SvgLimits::MIN_SPLINE_Y;
pub const MAX_SPLINE_Y: f32 = rune_image::SvgLimits::MAX_SPLINE_Y;
const MAX_ATTRS_PER_TAG: usize = rune_image::SvgLimits::MAX_ATTRS_PER_TAG;

const NON_RENDERING: [&str; 15] = [
    "defs", "clipPath", "mask", "symbol", "linearGradient", "radialGradient", "pattern", "marker",
    "filter", "title", "desc", "metadata", "style", "script", "foreignObject",
];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum AttrKind {
    R,
    Cx,
    Cy,
    Rx,
    Ry,
    X,
    Y,
    Width,
    Height,
    X1,
    Y1,
    X2,
    Y2,
    Opacity,
    FillOpacity,
    StrokeOpacity,
    StrokeWidth,
    StrokeDashoffset,
    StrokeDasharray,
    Transform(TransformKind),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum TransformKind {
    Translate,
    Scale,
    Rotate,
    SkewX,
    SkewY,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum CalcMode {
    Linear,
    Discrete,
    Spline,
    Paced,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct KeyVal {
    pub(super) v: [f32; 3],
    pub(super) len: u8,
}

impl KeyVal {
    pub(super) fn scalar(x: f32) -> Self {
        Self { v: [x, 0.0, 0.0], len: 1 }
    }
}

#[derive(Clone, Debug)]
pub(super) enum TrackValues {
    Scalar(Box<[KeyVal]>),
    Dash(Box<[DashArray]>),
}

impl TrackValues {
    pub(super) fn len(&self) -> usize {
        match self {
            Self::Scalar(v) => v.len(),
            Self::Dash(v) => v.len(),
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct Track {
    pub(super) target: u16,
    pub(super) attr: AttrKind,
    pub(super) begin: f32,
    /// `None` only for `<set>` with omitted or `"indefinite"` `dur` (one-shot switch at `begin`).
    pub(super) dur: Option<f32>,
    /// `None` means `repeatCount="indefinite"` (only on `<animate>`/`<animateTransform>`).
    pub(super) repeat: Option<f32>,
    pub(super) freeze: bool,
    pub(super) additive_sum: bool,
    pub(super) is_set: bool,
    pub(super) calc_mode: CalcMode,
    pub(super) values: TrackValues,
    /// Normalized `[0, 1]` keyTimes, always `values.len()` entries when `values.len() >= 2`.
    pub(super) key_times: Box<[f32]>,
    /// Spline control points `(x1, y1, x2, y2)`, always `values.len() - 1` entries when `Spline`.
    pub(super) key_splines: Box<[[f32; 4]]>,
}

/// Inherited paint state carried on `<g>` scopes (and resolved onto shapes).
#[derive(Clone, Copy, Debug)]
pub(super) struct PaintProps {
    pub(super) fill: Option<bool>,
    pub(super) stroke: Option<bool>,
    pub(super) stroke_width: Option<f32>,
    pub(super) fill_rule: Option<Fill>,
    pub(super) cap: Option<Cap>,
    pub(super) join: Option<Join>,
    pub(super) miter_limit: Option<f32>,
    pub(super) fill_opacity: Option<f32>,
    pub(super) stroke_opacity: Option<f32>,
    pub(super) stroke_dasharray: Option<DashArray>,
    pub(super) stroke_dashoffset: Option<f32>,
}

impl PaintProps {
    fn from_attrs(attrs: &[(&str, &str)], vb_diag: f32) -> Self {
        let get = |k: &str| find_attr(attrs, k);
        Self {
            fill: get("fill").map(|v| v.trim() != "none"),
            stroke: get("stroke").map(|v| v.trim() != "none"),
            stroke_width: get("stroke-width").and_then(parse_dim).map(|v| v.clamp(0.0, MAX_STROKE_WIDTH)),
            fill_rule: get("fill-rule").map(|v| if v.trim() == "evenodd" { Fill::EvenOdd } else { Fill::NonZero }),
            cap: get("stroke-linecap").map(|v| match v.trim() {
                "round" => Cap::Round,
                "square" => Cap::Square,
                _ => Cap::Butt,
            }),
            join: get("stroke-linejoin").map(|v| match v.trim() {
                "round" => Join::Round,
                "bevel" => Join::Bevel,
                _ => Join::Miter,
            }),
            miter_limit: get("stroke-miterlimit").and_then(parse_finite).map(|v| v.clamp(1.0, 100.0)),
            fill_opacity: get("fill-opacity").and_then(parse_opacity_opt),
            stroke_opacity: get("stroke-opacity").and_then(parse_opacity_opt),
            stroke_dasharray: get("stroke-dasharray").and_then(|v| dash::parse_dash_array(v, vb_diag, false)),
            stroke_dashoffset: get("stroke-dashoffset").and_then(|v| dash::parse_dash_len(v, vb_diag, true)),
        }
    }
}

#[derive(Clone)]
pub(super) enum BaseGeom {
    Circle { cx: f32, cy: f32, r: f32 },
    Ellipse { cx: f32, cy: f32, rx: f32, ry: f32 },
    Rect { x: f32, y: f32, w: f32, h: f32, rx: Option<f32>, ry: Option<f32> },
    Line { x1: f32, y1: f32, x2: f32, y2: f32 },
    Path(Box<[convex::El]>),
}

#[derive(Clone)]
pub(super) enum Op {
    PushGroup {
        node_id: u16,
        transform: Transform,
        opacity: f32,
        display_none: bool,
        paint: PaintProps,
        has_opacity_anim: bool,
    },
    PopGroup,
    DrawShape {
        node_id: u16,
        geom: BaseGeom,
        transform: Transform,
        opacity: f32,
        display_none: bool,
        paint: PaintProps,
        path_length: Option<f32>,
        non_scaling_stroke: bool,
    },
}

/// A compiled monochrome animated icon: flat op stream + validated SMIL tracks.
#[derive(Clone)]
pub(crate) struct CompiledAnim {
    pub(super) view_box: [f32; 4],
    pub(super) ops: Box<[Op]>,
    pub(super) tracks: Box<[Track]>,
    pub(super) node_count: u16,
    /// True when at least one track repeats indefinitely (`repeatCount="indefinite"`).
    pub(super) has_indefinite: bool,
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(std::mem::size_of::<CompiledAnim>() <= 56);
    assert!(std::mem::size_of::<Track>() <= 88);
};

/// Fast byte-level pre-check before touching the XML compiler.
#[inline]
pub(crate) fn may_be_animated(body: &str) -> bool {
    body.len() <= MAX_SVG_BYTES && (body.contains("<animate") || body.contains("<set"))
}

/// Result of compiling an SVG icon body against the monochrome SMIL subset and hostile-input caps.
pub(crate) enum CompileOutcome {
    /// Valid monochrome animated SVG with at least one supported SMIL track.
    Animated(CompiledAnim),
    /// Well-formed SVG within all caps, but with no supported SMIL tracks (safe to draw static).
    StaticOnly,
    /// Exceeded a hostile-input cap or contained invalid XML/geometry/transforms (draw blank).
    Rejected,
}

/// Compiles `body` (resolving a root `<svg viewBox="...">` or falling back to square `view`)
/// into a pre-parsed monochrome animation AST.
pub(crate) fn compile(body: &str, view: f32) -> CompileOutcome {
    compile_inner(body, view).unwrap_or(CompileOutcome::Rejected)
}

fn compile_inner(body: &str, view: f32) -> Option<CompileOutcome> {
    if !may_be_animated(body) {
        return None;
    }
    let view_box = super::super::view_box::resolve(body, view)?;
    if view_box[2].max(view_box[3]) < MIN_VIEW_DIM
        || view_box[0].abs() > MAX_COORD
        || view_box[1].abs() > MAX_COORD
    {
        return None;
    }
    if body.as_bytes().contains(&0) {
        return None;
    }

    let vb_diag = dash::view_box_diagonal(view_box);
    let mut scanner = XmlScanner::new(body);
    let mut ops: Vec<Op> = Vec::new();
    let mut tracks: Vec<Track> = Vec::new();
    let mut stack: Vec<StackEntry> = Vec::new();
    let mut elements = 0usize;
    let mut shapes = 0usize;
    let mut opacity_layers = 0usize;
    let mut next_node_id = 0u16;

    while let Some(tok) = scanner.next_token()? {
        match tok {
            Tok::Close(name) => {
                let top = stack.pop()?;
                if top.tag != name {
                    return None;
                }
                if top.pushed_group {
                    ops.push(Op::PopGroup);
                }
            }
            Tok::Open { tag, attrs, self_closing } => {
                elements += 1;
                if elements > MAX_ELEMENTS {
                    return None;
                }
                if stack.len() + usize::from(!self_closing) > MAX_DEPTH {
                    return None;
                }
                let in_hidden = stack.last().is_some_and(|e| e.skip_subtree);
                if in_hidden || NON_RENDERING.contains(&tag) {
                        if !self_closing {
                            stack.push(StackEntry { tag, node_id: None, pushed_group: false, skip_subtree: true, base_geom: None, base_paint: None, base_opacity: 1.0, has_transform: false });
                        }
                        continue;
                    }
                    match tag {
                        "g" | "a" | "svg" => {
                            let node_id = next_node_id;
                            next_node_id = next_node_id.checked_add(1)?;
                            let opacity = find_attr(&attrs, "opacity").and_then(parse_opacity_opt).unwrap_or(1.0);
                            let display_none = find_attr(&attrs, "display").is_some_and(|v| v.trim() == "none");
                            if opacity < 1.0 {
                                opacity_layers += 1;
                                if opacity_layers > MAX_LAYERS {
                                    return None;
                                }
                            }
                            let tr_attr = find_attr(&attrs, "transform");
                            let tr = match tr_attr {
                                Some(raw) => parse_transform_bounded(raw)?,
                                None => Transform::IDENTITY,
                            };
                            let paint = PaintProps::from_attrs(&attrs, vb_diag);
                            if !self_closing {
                                ops.push(Op::PushGroup { node_id, transform: tr, opacity, display_none, paint, has_opacity_anim: false });
                                stack.push(StackEntry {
                                    tag,
                                    node_id: Some(node_id),
                                    pushed_group: true,
                                    skip_subtree: false,
                                    base_geom: None,
                                    base_paint: Some(paint),
                                    base_opacity: opacity,
                                    has_transform: tr_attr.is_some(),
                                });
                            }
                        }
                        "circle" | "ellipse" | "rect" | "line" | "path" | "polyline" | "polygon" => {
                            shapes += 1;
                            if shapes > MAX_SHAPES {
                                return None;
                            }
                            let geom = parse_geom(tag, &attrs)?;
                            let node_id = next_node_id;
                            next_node_id = next_node_id.checked_add(1)?;
                            let opacity = find_attr(&attrs, "opacity").and_then(parse_opacity_opt).unwrap_or(1.0);
                            let display_none = find_attr(&attrs, "display").is_some_and(|v| v.trim() == "none");
                            let tr_attr = find_attr(&attrs, "transform");
                            let tr = match tr_attr {
                                Some(raw) => parse_transform_bounded(raw)?,
                                None => Transform::IDENTITY,
                            };
                            let paint = PaintProps::from_attrs(&attrs, vb_diag);
                            let path_length = find_attr(&attrs, "pathLength").and_then(dash::parse_path_length);
                            let non_scaling_stroke = find_attr(&attrs, "vector-effect").is_some_and(|v| v.trim() == "non-scaling-stroke");
                            ops.push(Op::DrawShape { node_id, geom: geom.clone(), transform: tr, opacity, display_none, paint, path_length, non_scaling_stroke });
                            if !self_closing {
                                stack.push(StackEntry {
                                    tag,
                                    node_id: Some(node_id),
                                    pushed_group: false,
                                    skip_subtree: false,
                                    base_geom: Some(geom),
                                    base_paint: Some(paint),
                                    base_opacity: opacity,
                                    has_transform: tr_attr.is_some(),
                                });
                            }
                        }
                        "animate" | "animateTransform" | "set" => {
                            if let Some(parent) = stack.last()
                                && let Some(target) = parent.node_id
                                && tracks.len() < MAX_ANIMATIONS
                                && let Some(track) = parse_track(tag, &attrs, target, &stack, vb_diag)
                            {
                                if track.attr == AttrKind::Opacity && parent.pushed_group {
                                    // A group whose opacity is animated may drop below 1.0 at runtime:
                                    // count it against MAX_LAYERS now and mark the PushGroup op.
                                    if parent.base_opacity >= 1.0 {
                                        opacity_layers += 1;
                                        if opacity_layers > MAX_LAYERS {
                                            return None;
                                        }
                                    }
                                    for op in ops.iter_mut().rev() {
                                        if let Op::PushGroup { node_id, has_opacity_anim, .. } = op
                                            && *node_id == target
                                        {
                                            *has_opacity_anim = true;
                                            break;
                                        }
                                    }
                                }
                                tracks.push(track);
                            }
                            if !self_closing {
                                stack.push(StackEntry { tag, node_id: None, pushed_group: false, skip_subtree: true, base_geom: None, base_paint: None, base_opacity: 1.0, has_transform: false });
                            }
                        }
                        _ => {
                            if !self_closing {
                                stack.push(StackEntry { tag, node_id: None, pushed_group: false, skip_subtree: true, base_geom: None, base_paint: None, base_opacity: 1.0, has_transform: false });
                            }
                        }
                    }
            }
        }
    }

    if !stack.is_empty() {
        return None;
    }
    if tracks.is_empty() || shapes == 0 {
        return Some(CompileOutcome::StaticOnly);
    }
    let has_indefinite = tracks.iter().any(|t| !t.is_set && t.repeat.is_none());
    Some(CompileOutcome::Animated(CompiledAnim {
        view_box,
        ops: ops.into_boxed_slice(),
        tracks: tracks.into_boxed_slice(),
        node_count: next_node_id,
        has_indefinite,
    }))
}

struct StackEntry<'a> {
    tag: &'a str,
    node_id: Option<u16>,
    pushed_group: bool,
    skip_subtree: bool,
    base_geom: Option<BaseGeom>,
    base_paint: Option<PaintProps>,
    base_opacity: f32,
    has_transform: bool,
}

fn parse_geom(tag: &str, attrs: &[(&str, &str)]) -> Option<BaseGeom> {
    let coord = |k: &str| find_attr(attrs, k).and_then(parse_dim).unwrap_or(0.0).clamp(-MAX_COORD, MAX_COORD);
    let nonneg = |k: &str| find_attr(attrs, k).and_then(parse_dim).unwrap_or(0.0).clamp(0.0, MAX_COORD);
    match tag {
        "circle" => Some(BaseGeom::Circle { cx: coord("cx"), cy: coord("cy"), r: nonneg("r") }),
        "ellipse" => Some(BaseGeom::Ellipse { cx: coord("cx"), cy: coord("cy"), rx: nonneg("rx"), ry: nonneg("ry") }),
        "rect" => Some(BaseGeom::Rect {
            x: coord("x"),
            y: coord("y"),
            w: nonneg("width"),
            h: nonneg("height"),
            rx: find_attr(attrs, "rx").and_then(parse_dim).map(|v| v.clamp(0.0, MAX_COORD)),
            ry: find_attr(attrs, "ry").and_then(parse_dim).map(|v| v.clamp(0.0, MAX_COORD)),
        }),
        "line" => Some(BaseGeom::Line { x1: coord("x1"), y1: coord("y1"), x2: coord("x2"), y2: coord("y2") }),
        "path" => {
            let d = find_attr(attrs, "d")?;
            if d.len() > MAX_PATH_BYTES {
                return None;
            }
            let mut cmds = 0usize;
            for b in d.bytes() {
                if matches!(b, b'M' | b'm' | b'L' | b'l' | b'H' | b'h' | b'V' | b'v' | b'C' | b'c' | b'S' | b's' | b'Q' | b'q' | b'T' | b't' | b'A' | b'a' | b'Z' | b'z') {
                    cmds += 1;
                    if cmds > MAX_PATH_COMMANDS {
                        return None;
                    }
                }
            }
            let parsed = convex::parse(d);
            if parsed.len() > MAX_PATH_COMMANDS * 4 {
                return None;
            }
            let pt_ok = |v: convex::V| v.x.is_finite() && v.y.is_finite() && v.x.abs() <= MAX_COORD && v.y.abs() <= MAX_COORD;
            for el in &parsed {
                let ok = match *el {
                    convex::El::Move(a) | convex::El::Line(a) => pt_ok(a),
                    convex::El::Quad(a, b) => pt_ok(a) && pt_ok(b),
                    convex::El::Cubic(a, b, c) => pt_ok(a) && pt_ok(b) && pt_ok(c),
                    convex::El::Conic(a, b, w) => pt_ok(a) && pt_ok(b) && w.is_finite() && w > 0.0 && w <= 1024.0,
                    convex::El::Close => true,
                };
                if !ok {
                    return None;
                }
            }
            Some(BaseGeom::Path(parsed.into_boxed_slice()))
        }
        "polyline" | "polygon" => {
            let raw = find_attr(attrs, "points")?;
            if raw.len() > MAX_PATH_BYTES {
                return None;
            }
            let nums = parse_bounded_numbers(raw, MAX_POINTS_NUMBERS)?;
            if nums.len() < 4 {
                return None;
            }
            let mut els = Vec::with_capacity(nums.len() / 2 + 1);
            for (i, &[x, y]) in nums.as_chunks::<2>().0.iter().enumerate() {
                let v = convex::V::new(x.clamp(-MAX_COORD, MAX_COORD), y.clamp(-MAX_COORD, MAX_COORD));
                els.push(if i == 0 { convex::El::Move(v) } else { convex::El::Line(v) });
            }
            if tag == "polygon" {
                els.push(convex::El::Close);
            }
            Some(BaseGeom::Path(els.into_boxed_slice()))
        }
        _ => None,
    }
}
