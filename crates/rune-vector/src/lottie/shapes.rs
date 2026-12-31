//! Bodymovin shape-layer item lowering: paths, rectangles, ellipses, polystars, fills,
//! gradients, strokes, dashes, trim paths, round corners, and repeaters.

use std::f32::consts::{FRAC_PI_2, PI};

use rune_json::Value;

use rune_core::color::Color;
use rune_shape::{
    Area, DEFAULT_MITER_LIMIT, FillRule, LineCap, LineJoin, Path, rounded_rect_points,
};

use super::anim::{
    LowerCtx, TimeMap, parse_color_track, parse_path_track, parse_scalar_track, parse_vec2_track,
    path_track_vertex_count, path_vertex_count,
};
use super::compose::{gradient_heap_stop_units, parse_gradient_track};
use super::limits::{LottieError, LottieWarningKind};
use super::lower::find_group_transform;
use super::parse::{JsonObj, field_array, field_bool, field_f32, field_i64, field_str, obj_get};
use super::super::item::VectorShape;
use super::super::morph::{MorphPath, ellipse_path, regular_polygon_path, star_path};
use super::super::scene::{MAX_GROUP_DEPTH, VectorNode};
use super::super::style::{VectorFill, VectorPaint, VectorStroke};
use super::super::track::{Track, TrackKey};
use super::super::transform::Transform2D;

mod compound;
mod repeater;
mod retained;

use repeater::apply_repeater;
pub(super) use retained::estimate_nodes_bytes;

const MAX_DASH_ARRAY_LEN: usize = 256;

#[derive(Clone)]
pub(super) struct TrimSpec {
    start: Track<f32>,
    end: Track<f32>,
    offset: Track<f32>,
}

#[derive(Clone, Default)]
struct AreaCache {
    non_zero: Option<Area>,
    even_odd: Option<Area>,
}

impl AreaCache {
    fn get_or_insert(
        &mut self,
        rule: FillRule,
        charged: &mut usize,
        ctx: &mut LowerCtx<'_>,
        build: impl FnOnce() -> Area,
    ) -> Result<Area, LottieError> {
        let slot = match rule {
            FillRule::NonZero | FillRule::InverseNonZero => &mut self.non_zero,
            FillRule::EvenOdd | FillRule::InverseEvenOdd => &mut self.even_odd,
        };
        if let Some(area) = slot {
            return Ok(area.clone());
        }
        let area = build();
        let verts = area.vertex_count();
        let extra = verts.saturating_sub(*charged);
        if extra > 0 {
            ctx.count_vertices(extra)?;
        }
        *charged = (*charged).max(verts);
        Ok(slot.insert(area).clone())
    }

    fn max_vertices(&self) -> usize {
        self.non_zero
            .as_ref()
            .map_or(0, Area::vertex_count)
            .max(self.even_odd.as_ref().map_or(0, Area::vertex_count))
    }
}

#[derive(Clone)]
enum ShapeGeom {
    Path {
        track: Track<Path>,
        areas: AreaCache,
        charged: usize,
    },
    Rect {
        center: Track<[f32; 2]>,
        size: Track<[f32; 2]>,
        radius: Track<f32>,
    },
    StaticRect {
        rect: [f32; 4],
        radii: [f32; 4],
        points: Vec<[f32; 2]>,
        areas: AreaCache,
        vertices: usize,
    },
    Ellipse {
        center: Track<[f32; 2]>,
        radius: Track<[f32; 2]>,
    },
    StaticEllipse {
        path: Path,
        areas: AreaCache,
        vertices: usize,
    },
    PolyStar {
        path: Path,
        center: Track<[f32; 2]>,
        rotate: Track<f32>,
        areas: AreaCache,
        vertices: usize,
    },
}

fn parse_trim(
    item: &JsonObj,
    time: TimeMap,
    ctx: &mut LowerCtx<'_>,
) -> Result<TrimSpec, LottieError> {
    let raw_s = parse_scalar_track(obj_get(item, "s"), 0.0, 0.01, time, ctx)?;
    let raw_e = parse_scalar_track(obj_get(item, "e"), 100.0, 0.01, time, ctx)?;
    let offset = parse_scalar_track(obj_get(item, "o"), 0.0, 1.0 / 360.0, time, ctx)?;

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
    rune_core::sort::small_sort_unstable_by(&mut times, |a, b| a.total_cmp(b).is_lt());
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

type GeomEntry = (usize, ShapeGeom, bool, bool);

pub(super) fn lower_shape_items(
    items: &[Value],
    time: TimeMap,
    inherited_trim: Option<&TrimSpec>,
    depth: usize,
    ctx: &mut LowerCtx<'_>,
) -> Result<Vec<VectorNode>, LottieError> {
    Ok(lower_shape_items_inner(items, time, inherited_trim, depth, false, ctx)?.0)
}

fn lower_shape_items_inner(
    items: &[Value],
    time: TimeMap,
    inherited_trim: Option<&TrimSpec>,
    depth: usize,
    export_geoms: bool,
    ctx: &mut LowerCtx<'_>,
) -> Result<(Vec<VectorNode>, Vec<GeomEntry>), LottieError> {
    if depth >= MAX_GROUP_DEPTH {
        return Ok((Vec::new(), Vec::new()));
    }
    ctx.count_walk_steps(items.len())?;

    let mut group_trim: Option<TrimSpec> = inherited_trim.cloned();
    let mut round_radius: Option<Track<f32>> = None;
    let mut repeater: Option<&JsonObj> = None;
    let mut last_paint_idx: Option<usize> = None;
    let mut has_group = false;
    let mut geoms: Vec<GeomEntry> = Vec::new();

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
                let before_verts = ctx.vertices_seen;
                let track = parse_path_track(obj_get(item, "ks"), rev, time, ctx)?;
                let charged = ctx.vertices_seen.saturating_sub(before_verts);
                geoms.push((
                    idx,
                    ShapeGeom::Path { track, areas: AreaCache::default(), charged },
                    false,
                    false,
                ));
            }
            "rc" => {
                ctx.count_shape()?;
                let center = parse_vec2_track(obj_get(item, "p"), [0.0, 0.0], 1.0, time, ctx)?;
                let size = parse_vec2_track(obj_get(item, "s"), [0.0, 0.0], 1.0, time, ctx)?;
                let radius = parse_scalar_track(obj_get(item, "r"), 0.0, 1.0, time, ctx)?;
                let rev = field_i64(item, "d").unwrap_or(1) == 3;
                geoms.push((idx, ShapeGeom::Rect { center, size, radius }, false, rev));
            }
            "el" => {
                ctx.count_shape()?;
                let center = parse_vec2_track(obj_get(item, "p"), [0.0, 0.0], 1.0, time, ctx)?;
                let radius = parse_vec2_track(obj_get(item, "s"), [0.0, 0.0], 0.5, time, ctx)?;
                // Bake constant center directly into the flattened path so gradient coordinates
                // remain group-local on the emitted `VectorShape` (identity local transform).
                // Like `ShapeGeom::Ellipse`, `d` is ignored so static and animated ellipses match.
                let geom = if center.is_constant() && radius.is_constant() {
                    let path = ellipse_path(center.sample(0.0), radius.sample(0.0));
                    let vertices = path_vertex_count(&path);
                    ctx.count_vertices(vertices)?;
                    ShapeGeom::StaticEllipse { path, areas: AreaCache::default(), vertices }
                } else {
                    ShapeGeom::Ellipse { center, radius }
                };
                let rev = field_i64(item, "d").unwrap_or(1) == 3;
                geoms.push((idx, geom, false, rev));
            }
            "sr" => {
                ctx.count_shape()?;
                let is_star = field_i64(item, "sy").unwrap_or(1) == 1;
                let pts_t = parse_scalar_track(obj_get(item, "pt"), 5.0, 1.0, time, ctx)?;
                let or_t = parse_scalar_track(obj_get(item, "or"), 20.0, 1.0, time, ctx)?;
                let ir_t = parse_scalar_track(obj_get(item, "ir"), 10.0, 1.0, time, ctx)?;
                let center = parse_vec2_track(obj_get(item, "p"), [0.0, 0.0], 1.0, time, ctx)?;
                let rotate = parse_scalar_track(obj_get(item, "r"), 0.0, PI / 180.0, time, ctx)?;
                // `VectorGeometry` has no animated polystar variant: `pt`/`or`/`ir` are sampled
                // at `t = 0.0` (and `os`/`is` ignored), while `p` and `r` animate via transform.
                let count = (pts_t.sample(0.0).round() as isize).clamp(3, 256) as usize;
                let outer = or_t.sample(0.0).max(0.0);
                let inner = ir_t.sample(0.0).max(0.0);
                let path = if is_star {
                    star_path([0.0, 0.0], outer, inner, count, -FRAC_PI_2)
                } else {
                    regular_polygon_path([0.0, 0.0], outer, count, -FRAC_PI_2)
                };
                let vertices = path_vertex_count(&path);
                ctx.count_vertices(vertices)?;
                geoms.push((
                    idx,
                    ShapeGeom::PolyStar {
                        path,
                        center,
                        rotate,
                        areas: AreaCache::default(),
                        vertices,
                    },
                    false,
                    field_i64(item, "d").unwrap_or(1) == 3,
                ));
            }
            "tm" => {
                group_trim = Some(parse_trim(item, time, ctx)?);
            }
            "rd" => {
                round_radius = Some(parse_scalar_track(obj_get(item, "r"), 0.0, 1.0, time, ctx)?);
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
            "gr" => {
                has_group = true;
            }
            "fl" | "gf" | "st" | "gs" => {
                last_paint_idx = Some(idx);
            }
            _ => {}
        }
    }

    // Freeze constant `"rc"` entries only after scanning the full group so `"rd"` is resolved.
    for (_, geom, _, _) in &mut geoms {
        if let ShapeGeom::Rect { center, size, radius } = geom
            && center.is_constant()
            && size.is_constant()
        {
            let eff_radius = if radius.is_constant() && radius.sample(0.0) <= 0.0 {
                round_radius.as_ref().unwrap_or(radius)
            } else {
                radius
            };
            if eff_radius.is_constant() {
                let c = center.sample(0.0);
                let s = size.sample(0.0);
                let rect = [c[0] - s[0] * 0.5, c[1] - s[1] * 0.5, s[0], s[1]];
                let r = eff_radius.sample(0.0);
                let radii = [if r.is_finite() { r.max(0.0) } else { 0.0 }; 4];
                let raw_points = rounded_rect_points(rect, radii);
                let points = if raw_points.len() < 3 { Vec::new() } else { raw_points };
                let vertices = points.len();
                ctx.count_vertices(vertices)?;
                *geom = ShapeGeom::StaticRect {
                    rect,
                    radii,
                    points,
                    areas: AreaCache::default(),
                    vertices,
                };
            }
        }
    }

    // Lower nested groups that precede a paint in this list (or an enclosing list) up front so
    // their transformed outlines are available to outer `fl`/`gf`/`st`/`gs` items, while keeping
    // each group's own rendered node for its original back-to-front slot below (on top of outer
    // paints). Groups with no following paint stay on the zero-overhead single-pass path.
    let mut prelowered_groups: Vec<(usize, Option<VectorNode>)> = Vec::new();
    if has_group && (export_geoms || last_paint_idx.is_some()) {
        let mut lifted_any = false;
        for (idx, iv) in items.iter().enumerate() {
            if !export_geoms && !last_paint_idx.is_some_and(|p| idx < p) {
                break;
            }
            let Some(item) = iv.as_object() else { continue };
            if field_bool(item, "hd") || field_str(item, "ty") != Some("gr") {
                continue;
            }
            let Some(sub) = field_array(item, "it") else {
                prelowered_groups.push((idx, None));
                continue;
            };
            let (gx, go) = find_group_transform(sub, time, ctx)?;
            let (sub_nodes, sub_geoms) =
                lower_shape_items_inner(sub, time, group_trim.as_ref(), depth + 1, true, ctx)?;
            if !sub_geoms.is_empty() {
                compound::lift_group_geoms(sub_geoms, idx, &gx, &mut geoms, ctx)?;
                lifted_any = true;
            }
            prelowered_groups.push((idx, compound::build_group_node(item, gx, go, sub_nodes)));
        }
        if lifted_any {
            geoms.sort_by_key(|entry| entry.0);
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
                if prelowered_groups.last().is_some_and(|&(g_idx, _)| g_idx == idx) {
                    if let Some((_, Some(node))) = prelowered_groups.pop() {
                        nodes.push(node);
                    }
                } else if let Some(sub) = field_array(item, "it") {
                    let (gx, go) = find_group_transform(sub, time, ctx)?;
                    let (sub_nodes, _) = lower_shape_items_inner(
                        sub,
                        time,
                        group_trim.as_ref(),
                        depth + 1,
                        false,
                        ctx,
                    )?;
                    if let Some(node) = compound::build_group_node(item, gx, go, sub_nodes) {
                        nodes.push(node);
                    }
                }
            }
            "fl" => {
                let color = parse_color_track(obj_get(item, "c"), Color::WHITE, time, ctx)?;
                let opacity = parse_scalar_track(obj_get(item, "o"), 100.0, 0.01, time, ctx)?;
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
                let opacity = parse_scalar_track(obj_get(item, "o"), 100.0, 0.01, time, ctx)?;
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
        nodes = apply_repeater(rp, nodes, time, ctx)?;
    }

    if !export_geoms {
        return Ok((nodes, Vec::new()));
    }
    if let Some(rr) = &round_radius {
        compound::apply_round_radius(&mut geoms, rr);
    }
    if let Some(rp) = repeater
        && !geoms.is_empty()
    {
        geoms = repeater::repeat_geoms(rp, geoms, time, ctx)?;
    }

    Ok((nodes, geoms))
}

fn parse_stroke(
    item: &JsonObj,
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
        parse_color_track(obj_get(item, "c"), Color::WHITE, time, ctx)?
    };
    let width = parse_scalar_track(obj_get(item, "w"), 1.0, 1.0, time, ctx)?;
    let opacity = parse_scalar_track(obj_get(item, "o"), 100.0, 0.01, time, ctx)?;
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
                    dash_offset = Some(parse_scalar_track(obj_get(dobj, "v"), 0.0, 1.0, time, ctx)?);
                }
                "d" | "g" => {
                    let v = parse_scalar_track(obj_get(dobj, "v"), 0.0, 1.0, time, ctx)?;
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
    rune_core::sort::small_sort_unstable_by(&mut times, |a, b| a.total_cmp(b).is_lt());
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
        ShapeGeom::Path { track, areas, .. } => {
            (path_track_vertex_count(track).max(areas.max_vertices()), track.key_count())
        }
        ShapeGeom::Rect { center, size, radius } => {
            (0, center.key_count() + size.key_count() + radius.key_count())
        }
        ShapeGeom::StaticRect { vertices, .. } => (*vertices, 0),
        ShapeGeom::Ellipse { center, radius } => (0, center.key_count() + radius.key_count()),
        ShapeGeom::StaticEllipse { vertices, .. } => (*vertices, 0),
        ShapeGeom::PolyStar { center, rotate, vertices, .. } => {
            (*vertices, center.key_count() + rotate.key_count())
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
    geoms: &mut [(usize, ShapeGeom, bool, bool)],
    paint_idx: usize,
    round_radius: Option<&Track<f32>>,
    fill: Option<VectorFill>,
    stroke: Option<VectorStroke>,
    out: &mut Vec<VectorNode>,
    ctx: &mut LowerCtx<'_>,
) -> Result<(), LottieError> {
    if stroke.is_none()
        && let Some(ref f) = fill
        && compound::needs_compound_fill(geoms, paint_idx, f)
    {
        return compound::emit_compound_fill(geoms, paint_idx, round_radius, f.clone(), out, ctx);
    }
    let paint_cost = fill
        .as_ref()
        .map_or(0, fill_copy_cost)
        .saturating_add(stroke.as_ref().map_or(0, stroke_copy_cost));
    let fill_rule = fill.as_ref().map(|f| f.rule);
    let mut paint_used = false;
    for (g_idx, geom, emitted, _) in geoms.iter_mut().rev() {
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
        let mut shape = match geom {
            ShapeGeom::Path { track, areas, charged } => {
                if track.is_constant() {
                    if let Some(rule) = fill_rule {
                        let area = areas.get_or_insert(rule, charged, ctx, || {
                            match track.as_constant() {
                                Some(p) => Area::new(p, rule),
                                None => Area::new(&track.sample(0.0), rule),
                            }
                        })?;
                        VectorShape::area(area)
                    } else {
                        VectorShape::path(track.sample(0.0))
                    }
                } else {
                    VectorShape::morph(MorphPath::from_track_paired(track.clone()))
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
            ShapeGeom::StaticRect { rect, radii, points, areas, vertices } => {
                if let Some(rule) = fill_rule {
                    let (r, rd) = (*rect, *radii);
                    VectorShape::area(areas.get_or_insert(rule, vertices, ctx, || {
                        Area::from_rounded_rect_points(r, rd, points.clone(), rule)
                    })?)
                } else if points.is_empty() {
                    VectorShape::path(Path::new())
                } else {
                    VectorShape::path(Path::new().polygon(points.clone()))
                }
            }
            ShapeGeom::Ellipse { center, radius } => {
                VectorShape::ellipse(center.clone(), radius.clone())
            }
            ShapeGeom::StaticEllipse { path, areas, vertices } => {
                if let Some(rule) = fill_rule {
                    VectorShape::area(areas.get_or_insert(rule, vertices, ctx, || {
                        Area::new(path, rule)
                    })?)
                } else {
                    VectorShape::path(path.clone())
                }
            }
            ShapeGeom::PolyStar { path, center, rotate, areas, vertices } => {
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
                    rune_core::sort::small_sort_unstable_by(&mut times, |a, b| a.total_cmp(b).is_lt());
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
                let base = if let Some(rule) = fill_rule {
                    VectorShape::area(
                        areas.get_or_insert(rule, vertices, ctx, || Area::new(path, rule))?,
                    )
                } else {
                    VectorShape::path(path.clone())
                };
                base.transform(xform)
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
