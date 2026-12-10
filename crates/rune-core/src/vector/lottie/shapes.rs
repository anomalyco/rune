//! Bodymovin shape-layer item lowering: paths, rectangles, ellipses, polystars, fills,
//! gradients, strokes, dashes, trim paths, round corners, and repeaters.

use std::f32::consts::{FRAC_PI_2, PI};

use serde_json::{Map, Value};

use crate::color::Color;
use crate::shape::{DEFAULT_MITER_LIMIT, FillRule, LineCap, LineJoin, Path};

use super::anim::{
    LowerCtx, TimeMap, parse_color_track, parse_path_track, parse_scalar_track, parse_vec2_track,
    path_track_vertex_count, path_vertex_count,
};
use super::compose::{gradient_heap_stop_units, parse_gradient_track, parse_transform};
use super::limits::{LottieError, LottieWarningKind};
use super::lower::find_group_transform;
use super::parse::{field_array, field_bool, field_f32, field_i64, field_obj, field_str};
use super::super::item::{VectorGeometry, VectorShape};
use super::super::morph::{MorphPath, regular_polygon_path, star_path};
use super::super::scene::{MAX_GROUP_DEPTH, VectorGroup, VectorNode};
use super::super::style::{VectorFill, VectorPaint, VectorStroke};
use super::super::track::{Track, TrackKey};
use super::super::transform::Transform2D;

const MAX_DASH_ARRAY_LEN: usize = 256;

#[derive(Clone)]
pub(super) struct TrimSpec {
    start: Track<f32>,
    end: Track<f32>,
    offset: Track<f32>,
}

#[derive(Clone)]
enum ShapeGeom {
    Path(Track<Path>),
    Rect {
        center: Track<[f32; 2]>,
        size: Track<[f32; 2]>,
        radius: Track<f32>,
    },
    Ellipse {
        center: Track<[f32; 2]>,
        radius: Track<[f32; 2]>,
    },
    PolyStar {
        path: Path,
        center: Track<[f32; 2]>,
        rotate: Track<f32>,
    },
}

fn parse_trim(
    item: &Map<String, Value>,
    time: TimeMap,
    ctx: &mut LowerCtx<'_>,
) -> Result<TrimSpec, LottieError> {
    let raw_s = parse_scalar_track(item.get("s"), 0.0, 0.01, time, ctx)?;
    let raw_e = parse_scalar_track(item.get("e"), 100.0, 0.01, time, ctx)?;
    let offset = parse_scalar_track(item.get("o"), 0.0, 1.0 / 360.0, time, ctx)?;

    // Normalize start > end (Lottie permits reversed trim bounds) into start <= end.
    if raw_s.is_constant() && raw_e.is_constant() {
        let a = raw_s.sample(0.0);
        let b = raw_e.sample(0.0);
        return Ok(TrimSpec {
            start: Track::constant(a.min(b)),
            end: Track::constant(a.max(b)),
            offset,
        });
    }
    let needs_swap = raw_s.sample(0.0) > raw_e.sample(0.0)
        || raw_s.iter_keys().any(|k| k.value > raw_e.sample(k.time as f64))
        || raw_e.iter_keys().any(|k| raw_s.sample(k.time as f64) > k.value);
    if !needs_swap {
        return Ok(TrimSpec { start: raw_s, end: raw_e, offset });
    }
    let mut times: Vec<f32> = raw_s
        .iter_keys()
        .map(|k| k.time)
        .chain(raw_e.iter_keys().map(|k| k.time))
        .collect();
    times.sort_unstable_by(f32::total_cmp);
    times.dedup_by(|a, b| (*a - *b).abs() <= 1e-4);
    times.truncate(ctx.limits.max_keyframes);
    let extra_keys =
        times.len().saturating_mul(2).saturating_sub(raw_s.key_count() + raw_e.key_count());
    if extra_keys > 0 {
        ctx.count_keyframes(extra_keys)?;
    }
    let mut s_keys = Vec::with_capacity(times.len());
    let mut e_keys = Vec::with_capacity(times.len());
    for t in times {
        let a = raw_s.sample(t as f64);
        let b = raw_e.sample(t as f64);
        s_keys.push(TrackKey::new(t, a.min(b)));
        e_keys.push(TrackKey::new(t, a.max(b)));
    }
    let start = Track::try_from_keys(s_keys).unwrap_or(raw_s);
    let end = Track::try_from_keys(e_keys).unwrap_or(raw_e);
    Ok(TrimSpec { start, end, offset })
}

pub(super) fn lower_shape_items(
    items: &[Value],
    time: TimeMap,
    inherited_trim: Option<&TrimSpec>,
    depth: usize,
    ctx: &mut LowerCtx<'_>,
) -> Result<Vec<VectorNode>, LottieError> {
    if depth >= MAX_GROUP_DEPTH {
        return Ok(Vec::new());
    }
    ctx.count_walk_steps(items.len())?;

    let mut group_trim: Option<TrimSpec> = inherited_trim.cloned();
    let mut round_radius: Option<Track<f32>> = None;
    let mut repeater: Option<&Map<String, Value>> = None;
    let mut geoms: Vec<(usize, ShapeGeom, bool)> = Vec::new();

    for (idx, iv) in items.iter().enumerate() {
        let Some(item) = iv.as_object() else { continue };
        if field_bool(item, "hd") {
            continue;
        }
        let ty = field_str(item, "ty").unwrap_or("");
        match ty {
            "sh" => {
                ctx.count_shape()?;
                let rev = field_i64(item, "d").unwrap_or(1) == 3;
                let path = parse_path_track(item.get("ks"), rev, time, ctx)?;
                geoms.push((idx, ShapeGeom::Path(path), false));
            }
            "rc" => {
                ctx.count_shape()?;
                let center = parse_vec2_track(item.get("p"), [0.0, 0.0], 1.0, time, ctx)?;
                let size = parse_vec2_track(item.get("s"), [0.0, 0.0], 1.0, time, ctx)?;
                let radius = parse_scalar_track(item.get("r"), 0.0, 1.0, time, ctx)?;
                geoms.push((idx, ShapeGeom::Rect { center, size, radius }, false));
            }
            "el" => {
                ctx.count_shape()?;
                let center = parse_vec2_track(item.get("p"), [0.0, 0.0], 1.0, time, ctx)?;
                let radius = parse_vec2_track(item.get("s"), [0.0, 0.0], 0.5, time, ctx)?;
                geoms.push((idx, ShapeGeom::Ellipse { center, radius }, false));
            }
            "sr" => {
                ctx.count_shape()?;
                let is_star = field_i64(item, "sy").unwrap_or(1) == 1;
                let pts_t = parse_scalar_track(item.get("pt"), 5.0, 1.0, time, ctx)?;
                let or_t = parse_scalar_track(item.get("or"), 20.0, 1.0, time, ctx)?;
                let ir_t = parse_scalar_track(item.get("ir"), 10.0, 1.0, time, ctx)?;
                let center = parse_vec2_track(item.get("p"), [0.0, 0.0], 1.0, time, ctx)?;
                let rotate = parse_scalar_track(item.get("r"), 0.0, PI / 180.0, time, ctx)?;
                let count = (pts_t.sample(0.0).round() as isize).clamp(3, 256) as usize;
                let outer = or_t.sample(0.0).max(0.0);
                let inner = ir_t.sample(0.0).max(0.0);
                let path = if is_star {
                    star_path([0.0, 0.0], outer, inner, count, -FRAC_PI_2)
                } else {
                    regular_polygon_path([0.0, 0.0], outer, count, -FRAC_PI_2)
                };
                ctx.count_vertices(path_vertex_count(&path))?;
                geoms.push((idx, ShapeGeom::PolyStar { path, center, rotate }, false));
            }
            "tm" => {
                group_trim = Some(parse_trim(item, time, ctx)?);
            }
            "rd" => {
                round_radius = Some(parse_scalar_track(item.get("r"), 0.0, 1.0, time, ctx)?);
            }
            "rp" => {
                repeater = Some(item);
            }
            "mm" => {
                ctx.warn(
                    LottieWarningKind::MergePathsDegraded,
                    "merge-paths boolean ops degrade to standard winding",
                );
            }
            _ => {}
        }
    }

    let mut nodes: Vec<VectorNode> = Vec::new();
    for idx in (0..items.len()).rev() {
        let Some(item) = items[idx].as_object() else { continue };
        if field_bool(item, "hd") {
            continue;
        }
        let ty = field_str(item, "ty").unwrap_or("");
        match ty {
            "gr" => {
                if let Some(sub) = field_array(item, "it") {
                    let (gx, go) = find_group_transform(sub, time, ctx)?;
                    let sub_nodes = lower_shape_items(sub, time, group_trim.as_ref(), depth + 1, ctx)?;
                    if !sub_nodes.is_empty() {
                        let mut g = VectorGroup::new().transform(gx).opacity(go);
                        if let Some(nm) = field_str(item, "nm") {
                            g = g.name(nm);
                        }
                        for n in sub_nodes {
                            g.push(n);
                        }
                        nodes.push(VectorNode::Group(g));
                    }
                }
            }
            "fl" => {
                let color = parse_color_track(item.get("c"), Color::WHITE, time, ctx)?;
                let opacity = parse_scalar_track(item.get("o"), 100.0, 0.01, time, ctx)?;
                let rule = if field_i64(item, "r").unwrap_or(1) == 2 {
                    FillRule::EvenOdd
                } else {
                    FillRule::NonZero
                };
                let fill = VectorFill::solid(color).rule(rule).opacity(opacity);
                emit_painted_geoms(&mut geoms, idx, round_radius.as_ref(), Some(fill), None, &mut nodes, ctx)?;
            }
            "gf" => {
                let grad = parse_gradient_track(item, time, ctx)?;
                let opacity = parse_scalar_track(item.get("o"), 100.0, 0.01, time, ctx)?;
                let rule = if field_i64(item, "r").unwrap_or(1) == 2 {
                    FillRule::EvenOdd
                } else {
                    FillRule::NonZero
                };
                let fill = VectorFill::gradient(grad).rule(rule).opacity(opacity);
                emit_painted_geoms(&mut geoms, idx, round_radius.as_ref(), Some(fill), None, &mut nodes, ctx)?;
            }
            "st" => {
                let stroke = parse_stroke(item, false, group_trim.as_ref(), time, ctx)?;
                emit_painted_geoms(&mut geoms, idx, round_radius.as_ref(), None, Some(stroke), &mut nodes, ctx)?;
            }
            "gs" => {
                let stroke = parse_stroke(item, true, group_trim.as_ref(), time, ctx)?;
                emit_painted_geoms(&mut geoms, idx, round_radius.as_ref(), None, Some(stroke), &mut nodes, ctx)?;
            }
            _ => {}
        }
    }

    if let Some(rp) = repeater
        && !nodes.is_empty()
    {
        return apply_repeater(rp, nodes, time, ctx);
    }

    Ok(nodes)
}

fn parse_stroke(
    item: &Map<String, Value>,
    is_gradient: bool,
    trim: Option<&TrimSpec>,
    time: TimeMap,
    ctx: &mut LowerCtx<'_>,
) -> Result<VectorStroke, LottieError> {
    let color = if is_gradient {
        let g = parse_gradient_track(item, time, ctx)?;
        if g.is_constant() {
            Track::constant(g.sample(0.0).sample(0.5))
        } else {
            let keys: Vec<TrackKey<Color>> = g
                .iter_keys()
                .map(|k| TrackKey::with_easing(k.time, k.value.sample(0.5), k.easing))
                .collect();
            Track::try_from_keys(keys).unwrap_or_else(|| Track::constant(Color::WHITE))
        }
    } else {
        parse_color_track(item.get("c"), Color::WHITE, time, ctx)?
    };
    let width = parse_scalar_track(item.get("w"), 1.0, 1.0, time, ctx)?;
    let opacity = parse_scalar_track(item.get("o"), 100.0, 0.01, time, ctx)?;
    let cap = match field_i64(item, "lc").unwrap_or(2) {
        1 => LineCap::Butt,
        3 => LineCap::Square,
        _ => LineCap::Round,
    };
    let join = match field_i64(item, "lj").unwrap_or(2) {
        1 => LineJoin::Miter,
        3 => LineJoin::Bevel,
        _ => LineJoin::Round,
    };
    let miter = field_f32(item, "ml").unwrap_or(DEFAULT_MITER_LIMIT);

    let mut stroke = VectorStroke::new(color, width)
        .cap(cap)
        .join(join)
        .miter_limit(miter)
        .opacity(opacity);

    if let Some(dashes) = field_array(item, "d") {
        ctx.count_walk_steps(dashes.len())?;
        let mut dash_array = Vec::new();
        let mut dash_offset: Option<Track<f32>> = None;
        for dv in dashes {
            let Some(dobj) = dv.as_object() else { continue };
            match field_str(dobj, "n").unwrap_or("") {
                "o" => {
                    dash_offset = Some(parse_scalar_track(dobj.get("v"), 0.0, 1.0, time, ctx)?);
                }
                "d" | "g" => {
                    let v = parse_scalar_track(dobj.get("v"), 0.0, 1.0, time, ctx)?;
                    if dash_array.len() < MAX_DASH_ARRAY_LEN {
                        dash_array.push(v.sample(0.0).max(0.0));
                    }
                }
                _ => {}
            }
        }
        if !dash_array.is_empty() {
            let dash_units = dash_array.len() / 16;
            if dash_units > 0 {
                ctx.count_keyframes(dash_units)?;
            }
            stroke = stroke.dash_array(dash_array);
            if let Some(off) = dash_offset {
                stroke = stroke.dash_offset(off);
            }
        }
    }

    if let Some(tr) = trim {
        stroke = stroke
            .trim(tr.start.clone(), tr.end.clone())
            .trim_offset(tr.offset.clone());
    }
    Ok(stroke)
}

fn build_rect_origin_track(
    center: &Track<[f32; 2]>,
    size: &Track<[f32; 2]>,
    max_keyframes: usize,
) -> Track<[f32; 2]> {
    let eval = |t: f64| {
        let c = center.sample(t);
        let s = size.sample(t);
        [c[0] - s[0] * 0.5, c[1] - s[1] * 0.5]
    };
    if center.is_constant() && size.is_constant() {
        return Track::constant(eval(0.0));
    }
    if size.is_constant() {
        let s = size.sample(0.0);
        let keys: Vec<TrackKey<[f32; 2]>> = center
            .iter_keys()
            .map(|k| TrackKey::with_easing(k.time, [k.value[0] - s[0] * 0.5, k.value[1] - s[1] * 0.5], k.easing))
            .collect();
        return Track::try_from_keys(keys).unwrap_or_else(|| Track::constant(eval(0.0)));
    }
    if center.is_constant() {
        let c = center.sample(0.0);
        let keys: Vec<TrackKey<[f32; 2]>> = size
            .iter_keys()
            .map(|k| TrackKey::with_easing(k.time, [c[0] - k.value[0] * 0.5, c[1] - k.value[1] * 0.5], k.easing))
            .collect();
        return Track::try_from_keys(keys).unwrap_or_else(|| Track::constant(eval(0.0)));
    }
    let mut times: Vec<f32> = center
        .iter_keys()
        .map(|k| k.time)
        .chain(size.iter_keys().map(|k| k.time))
        .collect();
    times.sort_unstable_by(f32::total_cmp);
    times.dedup_by(|a, b| (*a - *b).abs() <= 1e-4);
    times.truncate(max_keyframes);
    let keys: Vec<TrackKey<[f32; 2]>> =
        times.into_iter().map(|t| TrackKey::new(t, eval(t as f64))).collect();
    Track::try_from_keys(keys).unwrap_or_else(|| Track::constant(eval(0.0)))
}

fn build_uniform_radii_track(radius: &Track<f32>) -> Track<[f32; 4]> {
    if radius.is_constant() {
        let r = radius.sample(0.0).max(0.0);
        return Track::constant([r; 4]);
    }
    let keys: Vec<TrackKey<[f32; 4]>> = radius
        .iter_keys()
        .map(|k| {
            let r = k.value.max(0.0);
            TrackKey::with_easing(k.time, [r; 4], k.easing)
        })
        .collect();
    Track::try_from_keys(keys).unwrap_or_else(|| Track::constant([0.0; 4]))
}

fn geom_cost(geom: &ShapeGeom) -> (usize, usize) {
    match geom {
        ShapeGeom::Path(track) => (path_track_vertex_count(track), track.key_count()),
        ShapeGeom::Rect { center, size, radius } => {
            (0, center.key_count() + size.key_count() + radius.key_count())
        }
        ShapeGeom::Ellipse { center, radius } => (0, center.key_count() + radius.key_count()),
        ShapeGeom::PolyStar { path, center, rotate } => {
            (path_vertex_count(path), center.key_count() + rotate.key_count())
        }
    }
}

fn fill_copy_cost(fill: &VectorFill) -> usize {
    let mut units = fill.opacity.key_count();
    match &fill.paint {
        VectorPaint::Solid(t) => units = units.saturating_add(t.key_count()),
        VectorPaint::Gradient(t) => {
            units = units
                .saturating_add(t.key_count())
                .saturating_add(gradient_heap_stop_units(t));
        }
    }
    units
}

fn stroke_copy_cost(stroke: &VectorStroke) -> usize {
    stroke
        .color
        .key_count()
        .saturating_add(stroke.width.key_count())
        .saturating_add(stroke.dash_offset.key_count())
        .saturating_add(stroke.trim_start.key_count())
        .saturating_add(stroke.trim_end.key_count())
        .saturating_add(stroke.trim_offset.key_count())
        .saturating_add(stroke.opacity.key_count())
        .saturating_add(stroke.dash_array.len() / 16)
}

fn emit_painted_geoms(
    geoms: &mut [(usize, ShapeGeom, bool)],
    paint_idx: usize,
    round_radius: Option<&Track<f32>>,
    fill: Option<VectorFill>,
    stroke: Option<VectorStroke>,
    out: &mut Vec<VectorNode>,
    ctx: &mut LowerCtx<'_>,
) -> Result<(), LottieError> {
    let paint_cost = fill
        .as_ref()
        .map_or(0, fill_copy_cost)
        .saturating_add(stroke.as_ref().map_or(0, stroke_copy_cost));
    let mut paint_used = false;
    for (g_idx, geom, emitted) in geoms.iter_mut().rev() {
        if *g_idx >= paint_idx {
            continue;
        }
        ctx.count_shape()?;
        if *emitted {
            let (verts, keys) = geom_cost(geom);
            if verts > 0 {
                ctx.count_vertices(verts)?;
            }
            if keys > 0 {
                ctx.count_keyframes(keys)?;
            }
        }
        if paint_used && paint_cost > 0 {
            ctx.count_keyframes(paint_cost)?;
        }
        *emitted = true;
        paint_used = true;
        let mut shape = match &*geom {
            ShapeGeom::Path(track) => {
                if track.is_constant() {
                    VectorShape::path(track.sample(0.0))
                } else {
                    VectorShape::morph(MorphPath::from_track(track.clone()))
                }
            }
            ShapeGeom::Rect { center, size, radius } => {
                let origin = build_rect_origin_track(center, size, ctx.limits.max_keyframes);
                let eff_radius = if radius.is_constant() && radius.sample(0.0) <= 0.0 {
                    round_radius.unwrap_or(radius)
                } else {
                    radius
                };
                let radii = build_uniform_radii_track(eff_radius);
                VectorShape::animated_rect(origin, size.clone(), radii)
            }
            ShapeGeom::Ellipse { center, radius } => {
                VectorShape::ellipse(center.clone(), radius.clone())
            }
            ShapeGeom::PolyStar { path, center, rotate } => {
                let xform = if center.is_constant() && rotate.is_constant() {
                    Track::constant(
                        Transform2D::new()
                            .translated(center.sample(0.0))
                            .rotated(rotate.sample(0.0)),
                    )
                } else {
                    let mut times: Vec<f32> = center
                        .iter_keys()
                        .map(|k| k.time)
                        .chain(rotate.iter_keys().map(|k| k.time))
                        .collect();
                    if times.is_empty() {
                        times.push(0.0);
                    }
                    times.sort_unstable_by(f32::total_cmp);
                    times.dedup_by(|a, b| (*a - *b).abs() <= 1e-4);
                    times.truncate(ctx.limits.max_keyframes);
                    let keys: Vec<TrackKey<Transform2D>> = times
                        .into_iter()
                        .map(|t| {
                            TrackKey::new(
                                t,
                                Transform2D::new()
                                    .translated(center.sample(t as f64))
                                    .rotated(rotate.sample(t as f64)),
                            )
                        })
                        .collect();
                    Track::try_from_keys(keys)
                        .unwrap_or_else(|| Track::constant(Transform2D::IDENTITY))
                };
                VectorShape::path(path.clone()).transform(xform)
            }
        };
        if let Some(f) = &fill {
            shape = shape.fill(f.clone());
        }
        if let Some(s) = &stroke {
            shape = shape.stroke(s.clone());
        }
        out.push(VectorNode::Shape(shape));
    }
    Ok(())
}

#[derive(Clone, Copy, Default)]
struct SubtreeCost {
    nodes: usize,
    vertices: usize,
    keyframes: usize,
}

fn add_subtree_cost(nodes: &[VectorNode], depth: usize, cost: &mut SubtreeCost) {
    if depth >= MAX_GROUP_DEPTH {
        cost.nodes = cost.nodes.saturating_add(nodes.len());
        return;
    }
    for node in nodes {
        cost.nodes = cost.nodes.saturating_add(1);
        match node {
            VectorNode::Group(g) => {
                cost.keyframes = cost
                    .keyframes
                    .saturating_add(g.transform.key_count())
                    .saturating_add(g.opacity.key_count());
                if let Some(clip) = &g.clip {
                    cost.vertices =
                        cost.vertices.saturating_add(path_track_vertex_count(&clip.path));
                    cost.keyframes = cost.keyframes.saturating_add(clip.path.key_count());
                }
                if let Some(matte) = &g.matte {
                    cost.vertices =
                        cost.vertices.saturating_add(path_track_vertex_count(&matte.path));
                    cost.keyframes = cost.keyframes.saturating_add(matte.path.key_count());
                }
                add_subtree_cost(&g.children, depth + 1, cost);
            }
            VectorNode::Shape(s) => {
                cost.keyframes = cost
                    .keyframes
                    .saturating_add(s.transform.key_count())
                    .saturating_add(s.opacity.key_count());
                match &s.geometry {
                    VectorGeometry::Path(p) => {
                        cost.vertices = cost.vertices.saturating_add(path_vertex_count(p));
                    }
                    VectorGeometry::Morph(m) => {
                        cost.vertices = cost.vertices.saturating_add(m.vertex_count());
                        cost.keyframes = cost.keyframes.saturating_add(m.key_count());
                    }
                    VectorGeometry::Rect { origin, size, radii } => {
                        cost.keyframes = cost
                            .keyframes
                            .saturating_add(origin.key_count())
                            .saturating_add(size.key_count())
                            .saturating_add(radii.key_count());
                    }
                    VectorGeometry::Ellipse { center, radius } => {
                        cost.keyframes = cost
                            .keyframes
                            .saturating_add(center.key_count())
                            .saturating_add(radius.key_count());
                    }
                    VectorGeometry::Area(_) => {}
                }
                if let Some(fill) = &s.fill {
                    cost.keyframes = cost.keyframes.saturating_add(fill_copy_cost(fill));
                }
                if let Some(stroke) = &s.stroke {
                    cost.keyframes = cost.keyframes.saturating_add(stroke_copy_cost(stroke));
                }
            }
        }
    }
}

#[inline]
fn finite_or_zero(v: f32) -> f32 {
    if v.is_finite() { v } else { 0.0 }
}

/// Evaluates `base^k` for repeater step scale without producing `NaN` or `Inf` when negative
/// scales meet fractional `offset` values or zero scales meet negative exponents.
#[inline]
fn repeater_scale(base: f32, k: f32) -> f32 {
    if !base.is_finite() || !k.is_finite() {
        return 1.0;
    }
    let v = if base < 0.0 {
        let mag = base.abs().powf(k);
        let sign = if (k.round() as i64).rem_euclid(2) == 0 { 1.0 } else { -1.0 };
        sign * mag
    } else {
        base.powf(k)
    };
    if v.is_finite() { v } else { 0.0 }
}

fn apply_repeater(
    rp: &Map<String, Value>,
    base_nodes: Vec<VectorNode>,
    time: TimeMap,
    ctx: &mut LowerCtx<'_>,
) -> Result<Vec<VectorNode>, LottieError> {
    let copies_t = parse_scalar_track(rp.get("c"), 1.0, 1.0, time, ctx)?;
    let offset_t = parse_scalar_track(rp.get("o"), 0.0, 1.0, time, ctx)?;
    let copies = (copies_t.sample(0.0).round() as isize).clamp(0, ctx.limits.max_repeater_copies as isize) as usize;
    if copies == 0 {
        return Ok(Vec::new());
    }
    let extra_copies = copies.saturating_sub(1);
    if extra_copies > 0 {
        let mut cost = SubtreeCost::default();
        add_subtree_cost(&base_nodes, 0, &mut cost);
        let per_copy_nodes = cost.nodes.max(base_nodes.len());
        let added_shapes = extra_copies
            .checked_mul(per_copy_nodes)
            .ok_or(LottieError::ShapeLimitExceeded { max: ctx.limits.max_shapes })?;
        ctx.count_shapes(added_shapes)?;
        if cost.vertices > 0 {
            let added_vertices = extra_copies
                .checked_mul(cost.vertices)
                .ok_or(LottieError::VertexLimitExceeded { max: ctx.limits.max_total_vertices })?;
            ctx.count_vertices(added_vertices)?;
        }
        if cost.keyframes > 0 {
            let added_keys = extra_copies
                .checked_mul(cost.keyframes)
                .ok_or(LottieError::KeyframeLimitExceeded {
                    max: ctx.limits.max_total_keyframes,
                })?;
            ctx.count_keyframes(added_keys)?;
        }
    }
    let offset = offset_t.sample(0.0);
    let tr = field_obj(rp, "tr");
    let (step_xform_t, _) = parse_transform(rp.get("tr"), time, ctx)?;
    let step_t2d = step_xform_t.sample(0.0);
    let so = parse_scalar_track(tr.and_then(|m| m.get("so")), 100.0, 0.01, time, ctx)?.sample(0.0);
    let eo = parse_scalar_track(tr.and_then(|m| m.get("eo")), 100.0, 0.01, time, ctx)?.sample(0.0);

    let mut out = Vec::with_capacity(copies);
    for idx in 0..copies {
        let k = idx as f32 + offset;
        let frac = if copies > 1 { idx as f32 / (copies - 1) as f32 } else { 0.0 };
        let raw_opacity = so + (eo - so) * frac;
        let opacity = if raw_opacity.is_finite() { raw_opacity.clamp(0.0, 1.0) } else { 1.0 };
        let xform = Transform2D {
            translate: [
                finite_or_zero(step_t2d.translate[0] * k),
                finite_or_zero(step_t2d.translate[1] * k),
            ],
            scale: [repeater_scale(step_t2d.scale[0], k), repeater_scale(step_t2d.scale[1], k)],
            rotate: finite_or_zero(step_t2d.rotate * k),
            skew: [finite_or_zero(step_t2d.skew[0] * k), finite_or_zero(step_t2d.skew[1] * k)],
            pivot: step_t2d.pivot,
        };
        let mut g = VectorGroup::new().transform(xform).opacity(opacity);
        for n in &base_nodes {
            g.push(n.clone());
        }
        out.push(VectorNode::Group(g));
    }
    Ok(out)
}

#[inline]
fn track_heap_bytes<T>(track: &Track<T>) -> usize {
    if track.as_constant().is_some() {
        0
    } else {
        track.key_count().saturating_sub(1).saturating_mul(std::mem::size_of::<TrackKey<T>>())
    }
}

fn gradient_heap_bytes(track: &Track<crate::shape::Gradient>) -> usize {
    let stop_bytes = |n: usize| {
        if n > 2 { n.saturating_mul(std::mem::size_of::<(f32, Color)>()) } else { 0 }
    };
    if let Some(g) = track.as_constant() {
        return stop_bytes(g.stops().len());
    }
    let stops: usize = track
        .iter_keys()
        .map(|k| stop_bytes(k.value.stops().len()))
        .fold(0usize, usize::saturating_add);
    track_heap_bytes(track).saturating_add(stops)
}

/// Estimates retained CPU bytes across lowered [`VectorNode`] trees, including deep-cloned
/// keyframe tracks, heap-allocated gradient stops, path vertices, and stroke dash arrays.
pub(super) fn estimate_nodes_bytes(nodes: &[VectorNode], depth: usize) -> usize {
    let mut total = nodes.len().saturating_mul(std::mem::size_of::<VectorNode>());
    if depth >= MAX_GROUP_DEPTH {
        return total;
    }
    for node in nodes {
        match node {
            VectorNode::Group(g) => {
                total = total
                    .saturating_add(g.name.as_ref().map_or(0, String::len))
                    .saturating_add(track_heap_bytes(&g.transform))
                    .saturating_add(track_heap_bytes(&g.opacity));
                if let Some(clip) = &g.clip {
                    total = total
                        .saturating_add(track_heap_bytes(&clip.path))
                        .saturating_add(path_track_vertex_count(&clip.path).saturating_mul(16));
                }
                if let Some(matte) = &g.matte {
                    total = total
                        .saturating_add(track_heap_bytes(&matte.path))
                        .saturating_add(path_track_vertex_count(&matte.path).saturating_mul(16));
                }
                total = total.saturating_add(estimate_nodes_bytes(&g.children, depth + 1));
            }
            VectorNode::Shape(s) => {
                total = total
                    .saturating_add(s.name.as_ref().map_or(0, String::len))
                    .saturating_add(track_heap_bytes(&s.transform))
                    .saturating_add(track_heap_bytes(&s.opacity));
                match &s.geometry {
                    VectorGeometry::Path(p) => {
                        total = total.saturating_add(path_vertex_count(p).saturating_mul(16));
                    }
                    VectorGeometry::Morph(m) => {
                        total = total
                            .saturating_add(m.vertex_count().saturating_mul(16))
                            .saturating_add(m.key_count().saturating_mul(std::mem::size_of::<TrackKey<Path>>()));
                    }
                    VectorGeometry::Rect { origin, size, radii } => {
                        total = total
                            .saturating_add(track_heap_bytes(origin))
                            .saturating_add(track_heap_bytes(size))
                            .saturating_add(track_heap_bytes(radii));
                    }
                    VectorGeometry::Ellipse { center, radius } => {
                        total = total
                            .saturating_add(track_heap_bytes(center))
                            .saturating_add(track_heap_bytes(radius));
                    }
                    VectorGeometry::Area(_) => {}
                }
                if let Some(fill) = &s.fill {
                    total = total.saturating_add(track_heap_bytes(&fill.opacity));
                    match &fill.paint {
                        VectorPaint::Solid(t) => {
                            total = total.saturating_add(track_heap_bytes(t));
                        }
                        VectorPaint::Gradient(t) => {
                            total = total.saturating_add(gradient_heap_bytes(t));
                        }
                    }
                }
                if let Some(stroke) = &s.stroke {
                    total = total
                        .saturating_add(stroke.dash_array.len().saturating_mul(std::mem::size_of::<f32>()))
                        .saturating_add(track_heap_bytes(&stroke.color))
                        .saturating_add(track_heap_bytes(&stroke.width))
                        .saturating_add(track_heap_bytes(&stroke.dash_offset))
                        .saturating_add(track_heap_bytes(&stroke.trim_start))
                        .saturating_add(track_heap_bytes(&stroke.trim_end))
                        .saturating_add(track_heap_bytes(&stroke.trim_offset))
                        .saturating_add(track_heap_bytes(&stroke.opacity));
                }
            }
        }
    }
    total
}
