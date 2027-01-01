//! Bodymovin shape-layer item lowering: paths, rectangles, ellipses, polystars, fills,
//! gradients, strokes, dashes, trim paths, round corners, and repeaters.

use rune_core::color::Color;
use rune_json::Value;
use rune_shape::{Area, FillRule, Path};

use super::super::item::VectorShape;
use super::super::morph::MorphPath;
use super::super::scene::ext::{
    PolyStarSpec, ShapeExt, ellipse_path_scaled, orient_lottie_rect_points,
    rounded_rect_points_scaled,
};
use super::super::scene::{MAX_GROUP_DEPTH, VectorNode};
use super::super::style::{VectorFill, VectorPaint, VectorStroke};
use super::super::track::Track;
use super::anim::{
    LowerCtx, TimeMap, parse_color_track, parse_path_track_rounded, parse_scalar_track,
    parse_vec2_track, path_track_vertex_count, path_vertex_count,
};
use super::compose::{
    estimate_lottie_max_scale, gradient_heap_stop_units, lottie_transform_to_track,
    needs_exact_lottie_xform, parse_gradient_track,
};
use super::limits::{LottieError, LottieWarningKind};
use super::lower::find_group_transform;
use super::parse::{JsonObj, field_array, field_bool, field_i64, field_str, obj_get};

mod compound;
mod modifiers;
mod repeater;
mod retained;

use modifiers::{
    ParsedStroke, build_rect_origin_track, build_translate_rotate_track,
    build_uniform_radii_track, parse_polystar, parse_stroke, parse_trim,
};
pub(super) use modifiers::TrimSpec;
use repeater::apply_repeater;
pub(super) use retained::estimate_nodes_bytes;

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
        corners: Option<Box<crate::scene::ext::CornerTangents>>,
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
        anim: Option<Box<PolyStarSpec>>,
        areas: AreaCache,
        vertices: usize,
    },
}

type GeomEntry = (usize, ShapeGeom, bool, bool);

pub(super) fn lower_shape_items(
    items: &[Value],
    time: TimeMap,
    inherited_trim: Option<&TrimSpec>,
    depth: usize,
    ctx: &mut LowerCtx<'_>,
) -> Result<Vec<VectorNode>, LottieError> {
    Ok(lower_shape_items_inner(items, time, inherited_trim, None, depth, false, ctx)?.0)
}

fn lower_shape_items_inner(
    items: &[Value],
    time: TimeMap,
    inherited_trim: Option<&TrimSpec>,
    inherited_round: Option<&Track<f32>>,
    depth: usize,
    export_geoms: bool,
    ctx: &mut LowerCtx<'_>,
) -> Result<(Vec<VectorNode>, Vec<GeomEntry>), LottieError> {
    if depth >= MAX_GROUP_DEPTH {
        return Ok((Vec::new(), Vec::new()));
    }
    ctx.count_walk_steps(items.len())?;

    // Pre-scan for `rd` (round corners) and its index so preceding `sh` and `sr` geometries can
    // round their sharp Bézier anchors before flattening.
    let mut local_round: Option<(usize, Track<f32>)> = None;
    let mut has_miter_stroke = false;
    for (idx, iv) in items.iter().enumerate() {
        let Some(item) = iv.as_object() else { continue };
        if field_bool(item, "hd") { continue; }
        match field_str(item, "ty") {
            Some("rd") => {
                let r = parse_scalar_track(obj_get(item, "r"), 0.0, 1.0, time, ctx)?;
                local_round = Some((idx, r));
            }
            Some("st" | "gs") if field_i64(item, "lj").unwrap_or(2) == 1 => {
                has_miter_stroke = true;
            }
            _ => {}
        }
    }
    let round_for = |idx: usize| -> Option<&Track<f32>> {
        if let Some((r_idx, ref r)) = local_round
            && idx < r_idx
        {
            return Some(r);
        }
        inherited_round
    };
    let round_radius: Option<&Track<f32>> = local_round.as_ref().map(|(_, r)| r).or(inherited_round);

    let mut group_trim: Option<TrimSpec> = inherited_trim.cloned();
    let mut repeater: Option<&JsonObj> = None;
    let mut last_paint_idx: Option<usize> = None;
    let mut has_group = false;
    let mut geoms: Vec<GeomEntry> = Vec::new();
    let sc = ctx.flatten_scale;

    for (idx, iv) in items.iter().enumerate() {
        let Some(item) = iv.as_object() else { continue };
        if field_bool(item, "hd") {
            continue;
        }
        match field_str(item, "ty").unwrap_or("") {
            "sh" => {
                ctx.count_shape()?;
                let rev = field_i64(item, "d").unwrap_or(1) == 3;
                let before_verts = ctx.vertices_seen;
                let mut corners = None;
                let track = parse_path_track_rounded(obj_get(item, "ks"), rev, round_for(idx), (has_miter_stroke || export_geoms).then_some(&mut corners), time, ctx)?;
                let charged = ctx.vertices_seen.saturating_sub(before_verts);
                geoms.push((
                    idx,
                    ShapeGeom::Path { track, corners, areas: AreaCache::default(), charged },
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
                let geom = if center.is_constant() && radius.is_constant() {
                    let path = ellipse_path_scaled(center.sample(0.0), radius.sample(0.0), sc);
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
                let (geom, rev) = parse_polystar(item, round_for(idx), time, ctx)?;
                geoms.push((idx, geom, false, rev));
            }
            "tm" => {
                group_trim = Some(parse_trim(item, time, ctx)?);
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

    // Freeze constant `"rc"` entries after resolving `"rd"`; orient to start at top-right.
    for (g_idx, geom, _, _) in &mut geoms {
        if let ShapeGeom::Rect { center, size, radius } = geom
            && center.is_constant()
            && size.is_constant()
        {
            let eff_radius = if radius.is_constant() && radius.sample(0.0) <= 0.0 {
                round_for(*g_idx).unwrap_or(radius)
            } else {
                radius
            };
            if eff_radius.is_constant() {
                let c = center.sample(0.0);
                let s = size.sample(0.0);
                let rect = [c[0] - s[0] * 0.5, c[1] - s[1] * 0.5, s[0], s[1]];
                let r = eff_radius.sample(0.0);
                let r_clean = if r.is_finite() { r.max(0.0) } else { 0.0 };
                let radii = [r_clean; 4];
                let mut raw_points = rounded_rect_points_scaled(rect, radii, sc);
                orient_lottie_rect_points(&mut raw_points, rect, r_clean, false);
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
            let saved = ctx.flatten_scale;
            ctx.flatten_scale = (saved * estimate_lottie_max_scale(&gx)).clamp(1.0, 256.0);
            let sub_res = lower_shape_items_inner(
                sub,
                time,
                group_trim.as_ref(),
                round_for(idx),
                depth + 1,
                true,
                ctx,
            );
            ctx.flatten_scale = saved;
            let (sub_nodes, sub_geoms) = sub_res?;
            if !sub_geoms.is_empty() {
                if needs_exact_lottie_xform(&gx) && gx.is_constant() {
                    compound::lift_group_geoms_affine(sub_geoms, idx, gx.sample_affine(0.0), &mut geoms, ctx)?;
                } else {
                    let gx_track = lottie_transform_to_track(&gx);
                    compound::lift_group_geoms(sub_geoms, idx, &gx_track, &mut geoms, ctx)?;
                }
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
        match field_str(item, "ty").unwrap_or("") {
            "gr" => {
                if prelowered_groups.last().is_some_and(|&(g_idx, _)| g_idx == idx) {
                    if let Some((_, Some(node))) = prelowered_groups.pop() {
                        nodes.push(node);
                    }
                } else if let Some(sub) = field_array(item, "it") {
                    let (gx, go) = find_group_transform(sub, time, ctx)?;
                    let saved = ctx.flatten_scale;
                    ctx.flatten_scale = (saved * estimate_lottie_max_scale(&gx)).clamp(1.0, 256.0);
                    let sub_res = lower_shape_items_inner(
                        sub,
                        time,
                        group_trim.as_ref(),
                        round_for(idx),
                        depth + 1,
                        false,
                        ctx,
                    );
                    ctx.flatten_scale = saved;
                    let (sub_nodes, _) = sub_res?;
                    if let Some(node) = compound::build_group_node(item, gx, go, sub_nodes) {
                        nodes.push(node);
                    }
                }
            }
            "fl" => {
                let color = parse_color_track(obj_get(item, "c"), Color::WHITE, time, ctx)?;
                let opacity = parse_scalar_track(obj_get(item, "o"), 100.0, 0.01, time, ctx)?;
                let rule = if field_i64(item, "r").unwrap_or(1) == 2 { FillRule::EvenOdd } else { FillRule::NonZero };
                let fill = VectorFill::solid(color).rule(rule).opacity(opacity);
                emit_painted_geoms(&mut geoms, idx, round_radius, group_trim.as_ref(), Some(fill), None, &mut nodes, ctx)?;
            }
            "gf" => {
                let grad = parse_gradient_track(item, time, ctx)?;
                let opacity = parse_scalar_track(obj_get(item, "o"), 100.0, 0.01, time, ctx)?;
                let rule = if field_i64(item, "r").unwrap_or(1) == 2 { FillRule::EvenOdd } else { FillRule::NonZero };
                let fill = VectorFill::gradient(grad).rule(rule).opacity(opacity);
                emit_painted_geoms(&mut geoms, idx, round_radius, group_trim.as_ref(), Some(fill), None, &mut nodes, ctx)?;
            }
            "st" => {
                let stroke = parse_stroke(item, false, group_trim.as_ref(), time, ctx)?;
                emit_painted_geoms(&mut geoms, idx, round_radius, group_trim.as_ref(), None, Some(stroke), &mut nodes, ctx)?;
            }
            "gs" => {
                let stroke = parse_stroke(item, true, group_trim.as_ref(), time, ctx)?;
                emit_painted_geoms(&mut geoms, idx, round_radius, group_trim.as_ref(), None, Some(stroke), &mut nodes, ctx)?;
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
    if let Some(rr) = round_radius {
        compound::apply_round_radius(&mut geoms, rr);
    }
    if let Some(rp) = repeater
        && !geoms.is_empty()
    {
        geoms = repeater::repeat_geoms(rp, geoms, time, ctx)?;
    }
    Ok((nodes, geoms))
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

fn attach_paint_ext(
    shape: &mut VectorShape,
    fill_trim: Option<&TrimSpec>,
    stroke: Option<&ParsedStroke>,
) {
    let need_fill_trim = fill_trim.is_some();
    let need_stroke_ext = stroke.is_some_and(|s| {
        s.gradient.is_some()
            || !s.dash_tracks.is_empty()
            || s.trim_simultaneous
            || (s.stroke.cap == rune_shape::LineCap::Round && s.stroke.join == rune_shape::LineJoin::Round)
    });
    if !need_fill_trim && !need_stroke_ext {
        return;
    }
    let ext = shape.ext.get_or_insert_with(|| Box::new(ShapeExt::default()));
    if let Some(ft) = fill_trim {
        ext.fill_trim = Some(ft.to_tracks());
    }
    if let Some(ps) = stroke {
        ext.stroke_gradient = ps.gradient.clone();
        ext.dash_tracks = ps.dash_tracks.clone();
        ext.stroke_trim_simultaneous = ps.trim_simultaneous;
        ext.stroke_overlap_free = ps.stroke.cap == rune_shape::LineCap::Round
            && ps.stroke.join == rune_shape::LineJoin::Round;
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_painted_geoms(
    geoms: &mut [(usize, ShapeGeom, bool, bool)],
    paint_idx: usize,
    round_radius: Option<&Track<f32>>,
    trim: Option<&TrimSpec>,
    fill: Option<VectorFill>,
    stroke: Option<ParsedStroke>,
    out: &mut Vec<VectorNode>,
    ctx: &mut LowerCtx<'_>,
) -> Result<(), LottieError> {
    let seq_trim = trim.is_some_and(|t| !t.simultaneous)
        && geoms.iter().filter(|(i, _, _, _)| *i < paint_idx).count() >= 2;
    if stroke.is_none()
        && let Some(ref f) = fill
        && (seq_trim || compound::needs_compound_fill(geoms, paint_idx, f))
    {
        return compound::emit_compound_fill(geoms, paint_idx, round_radius, trim, f.clone(), out, ctx);
    }
    if seq_trim
        && fill.is_none()
        && let Some(ps) = stroke
    {
        return compound::emit_compound_stroke(geoms, paint_idx, round_radius, ps, out, ctx);
    }

    let paint_cost = fill
        .as_ref()
        .map_or(0, fill_copy_cost)
        .saturating_add(stroke.as_ref().map_or(0, |s| stroke_copy_cost(&s.stroke)));
    let fill_rule = fill.as_ref().map(|f| f.rule);
    let fill_trim = if fill.is_some() { trim } else { None };
    let mut paint_used = false;
    for (g_idx, geom, emitted, rev) in geoms.iter_mut().rev() {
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
            ShapeGeom::Path { track, corners, areas, charged } => {
                let mut s = if track.is_constant() {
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
                };
                if let Some(ct) = corners
                    && stroke.as_ref().is_some_and(|ps| ps.stroke.join == rune_shape::LineJoin::Miter)
                {
                    s.ext.get_or_insert_with(|| Box::new(ShapeExt::default())).corner_tangents = Some(ct.clone());
                }
                s
            }
            ShapeGeom::Rect { center, size, radius } => {
                let origin = build_rect_origin_track(center, size);
                let eff_radius = if radius.is_constant() && radius.sample(0.0) <= 0.0 {
                    round_radius.unwrap_or(radius)
                } else {
                    radius
                };
                let radii = build_uniform_radii_track(eff_radius);
                let mut s = VectorShape::animated_rect(origin, size.clone(), radii);
                if stroke.is_some() || fill_trim.is_some() {
                    let ext = s.ext.get_or_insert_with(|| Box::new(ShapeExt::default()));
                    ext.rect_top_right = true;
                    ext.rect_reverse = *rev;
                }
                s
            }
            ShapeGeom::StaticRect { rect, radii, points, areas, vertices } => {
                if let Some(rule) = fill_rule
                    && (fill_trim.is_none() || !*rev)
                {
                    let (r, rd) = (*rect, *radii);
                    VectorShape::area(areas.get_or_insert(rule, vertices, ctx, || {
                        Area::from_rounded_rect_points(r, rd, points.clone(), rule)
                    })?)
                } else if points.is_empty() {
                    VectorShape::path(Path::new())
                } else {
                    let mut pts = points.clone();
                    if *rev && pts.len() > 2 {
                        pts[1..].reverse();
                    }
                    VectorShape::path(Path::new().polygon(pts))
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
            ShapeGeom::PolyStar { path, center, rotate, anim, areas, vertices } => {
                let xform = build_translate_rotate_track(center, rotate);
                let mut base = if let Some(spec) = anim {
                    let mut s = VectorShape::path(Path::new());
                    s.ext = Some(Box::new(ShapeExt {
                        polystar: Some(spec.clone()),
                        ..Default::default()
                    }));
                    s
                } else if let Some(rule) = fill_rule {
                    VectorShape::area(
                        areas.get_or_insert(rule, vertices, ctx, || Area::new(path, rule))?,
                    )
                } else {
                    VectorShape::path(path.clone())
                };
                base = base.transform(xform);
                base
            }
        };
        if let Some(f) = &fill {
            shape = shape.fill(f.clone());
        }
        if let Some(ps) = &stroke {
            shape = shape.stroke(ps.stroke.clone());
        }
        attach_paint_ext(&mut shape, fill_trim, stroke.as_ref());
        out.push(VectorNode::Shape(shape));
    }
    Ok(())
}