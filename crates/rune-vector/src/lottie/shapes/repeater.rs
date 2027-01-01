//! Bodymovin repeater (`rp`) expansion: copy-count budgeting against the lowered subtree's node,
//! vertex, and keyframe cost, then per-copy stepped transform and opacity groups.

use super::super::anim::{
    LowerCtx, TimeMap, parse_scalar_track, path_track_vertex_count, path_vertex_count,
};
use super::super::compose::parse_transform;
use super::super::limits::LottieError;
use super::super::parse::{JsonObj, field_i64, field_obj, obj_get};
use super::compound::lift_group_geoms;
use super::{GeomEntry, fill_copy_cost, geom_cost, stroke_copy_cost};
use crate::item::VectorGeometry;
use crate::scene::{MAX_GROUP_DEPTH, VectorGroup, VectorNode};
use crate::track::Track;
use crate::transform::Transform2D;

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
                    VectorGeometry::Area(a) => {
                        cost.vertices = cost.vertices.saturating_add(a.vertex_count());
                    }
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

pub(super) fn apply_repeater(
    rp: &JsonObj,
    base_nodes: Vec<VectorNode>,
    time: TimeMap,
    ctx: &mut LowerCtx<'_>,
) -> Result<Vec<VectorNode>, LottieError> {
    let copies_t = parse_scalar_track(obj_get(rp, "c"), 1.0, 1.0, time, ctx)?;
    let offset_t = parse_scalar_track(obj_get(rp, "o"), 0.0, 1.0, time, ctx)?;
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
    let (step_xform_t, _) = parse_transform(obj_get(rp, "tr"), time, ctx)?;
    let step_t2d = step_xform_t.sample(0.0);
    let so = parse_scalar_track(tr.and_then(|m| obj_get(m, "so")), 100.0, 0.01, time, ctx)?.sample(0.0);
    let eo = parse_scalar_track(tr.and_then(|m| obj_get(m, "eo")), 100.0, 0.01, time, ctx)?.sample(0.0);

    let mut out = Vec::with_capacity(copies);
    for idx in 0..copies {
        let k = idx as f32 + offset;
        let frac = if copies > 1 { idx as f32 / (copies - 1) as f32 } else { 0.0 };
        let raw_opacity = so + (eo - so) * frac;
        let opacity = if raw_opacity.is_finite() { raw_opacity.clamp(0.0, 1.0) } else { 1.0 };
        let xform = repeater_step_xform(step_t2d, k);
        let mut g = VectorGroup::new().transform(xform).opacity(opacity);
        for n in &base_nodes {
            g.push(n.clone());
        }
        out.push(VectorNode::Group(g));
    }
    // Bodymovin `m: 1` ("Above", default) draws each subsequent copy underneath the one before;
    // `m: 2` ("Below") draws each subsequent copy on top.
    if field_i64(rp, "m").unwrap_or(1) == 1 {
        out.reverse();
    }
    Ok(out)
}

#[inline]
fn repeater_step_xform(step_t2d: Transform2D, k: f32) -> Transform2D {
    Transform2D {
        translate: [
            finite_or_zero(step_t2d.translate[0] * k),
            finite_or_zero(step_t2d.translate[1] * k),
        ],
        scale: [repeater_scale(step_t2d.scale[0], k), repeater_scale(step_t2d.scale[1], k)],
        rotate: finite_or_zero(step_t2d.rotate * k),
        skew: [finite_or_zero(step_t2d.skew[0] * k), finite_or_zero(step_t2d.skew[1] * k)],
        pivot: step_t2d.pivot,
    }
}

/// Expands exported shape geometries through a group's repeater (`rp`) so an outer fill or stroke
/// paints every repeated copy, enforcing the same shape, vertex, and keyframe budgets as
/// [`apply_repeater`].
pub(super) fn repeat_geoms(
    rp: &JsonObj,
    base_geoms: Vec<GeomEntry>,
    time: TimeMap,
    ctx: &mut LowerCtx<'_>,
) -> Result<Vec<GeomEntry>, LottieError> {
    let copies_t = parse_scalar_track(obj_get(rp, "c"), 1.0, 1.0, time, ctx)?;
    let offset_t = parse_scalar_track(obj_get(rp, "o"), 0.0, 1.0, time, ctx)?;
    let copies = (copies_t.sample(0.0).round() as isize)
        .clamp(0, ctx.limits.max_repeater_copies as isize) as usize;
    if copies == 0 {
        return Ok(Vec::new());
    }
    let extra_copies = copies.saturating_sub(1);
    if extra_copies > 0 {
        let mut verts = 0usize;
        let mut keys = 0usize;
        for (_, g, _, _) in &base_geoms {
            let (v, k) = geom_cost(g);
            verts = verts.saturating_add(v);
            keys = keys.saturating_add(k);
        }
        let added_shapes = extra_copies
            .checked_mul(base_geoms.len())
            .ok_or(LottieError::ShapeLimitExceeded { max: ctx.limits.max_shapes })?;
        ctx.count_shapes(added_shapes)?;
        if verts > 0 {
            let added_verts = extra_copies
                .checked_mul(verts)
                .ok_or(LottieError::VertexLimitExceeded { max: ctx.limits.max_total_vertices })?;
            ctx.count_vertices(added_verts)?;
        }
        if keys > 0 {
            let added_keys = extra_copies
                .checked_mul(keys)
                .ok_or(LottieError::KeyframeLimitExceeded {
                    max: ctx.limits.max_total_keyframes,
                })?;
            ctx.count_keyframes(added_keys)?;
        }
    }
    let offset = offset_t.sample(0.0);
    let (step_xform_t, _) = parse_transform(obj_get(rp, "tr"), time, ctx)?;
    let step_t2d = step_xform_t.sample(0.0);
    let mut out = Vec::with_capacity(base_geoms.len().saturating_mul(copies));
    if copies == 1 {
        let xform = Track::constant(repeater_step_xform(step_t2d, offset));
        lift_group_geoms(base_geoms, 0, &xform, &mut out, ctx)?;
        return Ok(out);
    }
    for idx in 0..copies {
        let xform = Track::constant(repeater_step_xform(step_t2d, idx as f32 + offset));
        let copy: Vec<GeomEntry> = if idx == 0 {
            base_geoms.clone()
        } else {
            // Extra copies were charged above; mark un-emitted so the first outer paint does not
            // double-charge their vertices and keyframes.
            base_geoms.iter().map(|(i, g, _, r)| (*i, g.clone(), false, *r)).collect()
        };
        lift_group_geoms(copy, idx, &xform, &mut out, ctx)?;
    }
    Ok(out)
}
