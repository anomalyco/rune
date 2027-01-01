//! Compound-fill lowering when multiple Lottie shape geometries in one group share a single fill
//! (`fl` / `gf`), so opposite-winding holes, `EvenOdd` rules, and translucent overlaps evaluate
//! together under one [`FillRule`].

use rune_shape::{Area, FillRule, Path};

use crate::lottie::anim::{LowerCtx, path_vertex_count};
use crate::lottie::limits::LottieError;
use crate::lottie::lower::masks::{
    combine_path_tracks, reverse_path_winding, sample_ellipse_to_path, sample_rect_to_path,
    transform_path_track,
};
use crate::morph::{MorphPath, transform_path};
use std::sync::Arc;

use crate::lottie::compose::{lottie_transform_to_track, needs_exact_lottie_xform};
use crate::lottie::lower::masks::cap_times_preserving_span;
use crate::lottie::parse::{JsonObj, field_str};
use crate::scene::ext::{GroupExt, LottieTransform, TransformChain};
use crate::scene::{VectorGroup, VectorNode};
use crate::style::{VectorFill, VectorPaint};
use crate::track::{Track, TrackEasing, TrackKey};
use crate::transform::{Affine2, Transform2D};
use crate::VectorShape;

use super::modifiers::{ParsedStroke, TrimSpec, build_translate_rotate_track};
use super::{AreaCache, GeomEntry, ShapeGeom, attach_paint_ext, geom_cost};

const OPAQUE_EPS: f32 = 1.0 - 1e-4;

fn fill_is_opaque(fill: &VectorFill) -> bool {
    let op_ok = if let Some(&o) = fill.opacity.as_constant() {
        o >= OPAQUE_EPS
    } else if fill.opacity.is_eval() {
        false
    } else {
        fill.opacity.iter_keys().all(|k| k.value >= OPAQUE_EPS)
    };
    if !op_ok {
        return false;
    }
    match &fill.paint {
        VectorPaint::Solid(t) => {
            if let Some(c) = t.as_constant() {
                c.a >= OPAQUE_EPS
            } else if t.is_eval() {
                t.is_opaque_srgb(OPAQUE_EPS)
            } else {
                t.iter_keys().all(|k| k.value.a >= OPAQUE_EPS)
            }
        }
        VectorPaint::Gradient(t) => {
            let grad_opaque = |g: &rune_shape::Gradient| {
                g.stops().iter().all(|&(_, c)| c.a >= OPAQUE_EPS)
            };
            if let Some(g) = t.as_constant() {
                grad_opaque(g)
            } else {
                t.iter_keys().all(|k| grad_opaque(&k.value))
            }
        }
    }
}

fn signed_area_sign(pts: &[[f32; 2]]) -> i8 {
    if pts.len() < 3 {
        return 0;
    }
    let mut area2 = 0.0f64;
    let mut prev = pts[pts.len() - 1];
    for &curr in pts {
        area2 += (prev[0] as f64) * (curr[1] as f64) - (curr[0] as f64) * (prev[1] as f64);
        prev = curr;
    }
    if !area2.is_finite() || area2.abs() <= 1e-6 {
        0
    } else if area2 > 0.0 {
        1
    } else {
        -1
    }
}

/// Returns `true` when `>= 2` preceding geometries sharing `fill` must be merged into a single
/// compound shape so the fill rule and alpha match lottie-web.
///
/// Opaque `NonZero` fills over same-winding primitives (`rc`, `el`, `sr`) keep their separate
/// shapes so axis-aligned rounded rectangles retain the SDF `Op::Rect` fast path and per-shape
/// `Area` cache.
pub(super) fn needs_compound_fill(
    geoms: &[(usize, ShapeGeom, bool, bool)],
    paint_idx: usize,
    fill: &VectorFill,
) -> bool {
    let mut count = 0usize;
    let mut seen_sign = 0i8;
    let mut mixed_or_path = false;
    for (g_idx, geom, _, rev) in geoms {
        if *g_idx >= paint_idx {
            continue;
        }
        count += 1;
        if mixed_or_path {
            continue;
        }
        let sign = match geom {
            ShapeGeom::Path { .. } => {
                mixed_or_path = true;
                continue;
            }
            ShapeGeom::Rect { .. } | ShapeGeom::Ellipse { .. } => if *rev { -1 } else { 1 },
            ShapeGeom::StaticRect { points, .. } => {
                let s = signed_area_sign(points);
                if *rev { -s } else { s }
            }
            ShapeGeom::StaticEllipse { path, .. } | ShapeGeom::PolyStar { path, .. } => {
                let s = path.subpaths.first().map_or(0, |sp| signed_area_sign(&sp.points));
                if *rev { -s } else { s }
            }
        };
        if sign != 0 {
            if seen_sign == 0 {
                seen_sign = sign;
            } else if seen_sign != sign {
                mixed_or_path = true;
            }
        }
    }
    if count < 2 {
        return false;
    }
    fill.rule != FillRule::NonZero || mixed_or_path || !fill_is_opaque(fill)
}

fn geom_is_static(geom: &ShapeGeom) -> bool {
    match geom {
        ShapeGeom::Path { track, .. } => track.is_constant(),
        ShapeGeom::StaticRect { .. } | ShapeGeom::StaticEllipse { .. } => true,
        ShapeGeom::Rect { .. } | ShapeGeom::Ellipse { .. } => false,
        ShapeGeom::PolyStar { center, rotate, anim, .. } => {
            anim.is_none() && center.is_constant() && rotate.is_constant()
        }
    }
}

fn append_static_geom(geom: &ShapeGeom, rev: bool, out: &mut Path) {
    match geom {
        ShapeGeom::Path { track, .. } => {
            // `sh` already applied `d == 3` reversal in `parse_path_track`.
            let p = match track.as_constant() {
                Some(p) => p.clone(),
                None => track.sample(0.0),
            };
            out.subpaths.extend(p.subpaths);
        }
        ShapeGeom::StaticRect { points, .. } => {
            if points.len() >= 3 {
                let mut pts = points.clone();
                if rev && pts.len() > 2 {
                    pts[1..].reverse();
                }
                out.subpaths.push(rune_shape::Subpath { points: pts, closed: true });
            }
        }
        ShapeGeom::StaticEllipse { path, .. } => {
            let mut p = path.clone();
            if rev {
                reverse_path_winding(&mut p);
            }
            out.subpaths.extend(p.subpaths);
        }
        ShapeGeom::PolyStar { path, center, rotate, .. } => {
            let m = Transform2D::new()
                .translated(center.sample(0.0))
                .rotated(rotate.sample(0.0))
                .to_affine();
            let mut p = transform_path(path, m);
            if rev {
                reverse_path_winding(&mut p);
            }
            out.subpaths.extend(p.subpaths);
        }
        ShapeGeom::Rect { .. } | ShapeGeom::Ellipse { .. } => {}
    }
}

fn geom_to_path_track(
    geom: &ShapeGeom,
    rev: bool,
    round_radius: Option<&Track<f32>>,
    ctx: &mut LowerCtx<'_>,
) -> Result<Track<Path>, LottieError> {
    match geom {
        ShapeGeom::Path { track, .. } => Ok(track.clone()),
        ShapeGeom::Rect { center, size, radius } => {
            let eff_radius = if radius.is_constant() && radius.sample(0.0) <= 0.0 {
                round_radius.unwrap_or(radius)
            } else {
                radius
            };
            sample_rect_to_path(center, size, eff_radius, rev, ctx)
        }
        ShapeGeom::Ellipse { center, radius } => {
            sample_ellipse_to_path(center, radius, rev, ctx)
        }
        ShapeGeom::StaticRect { .. } | ShapeGeom::StaticEllipse { .. } => {
            let mut p = Path::new();
            append_static_geom(geom, rev, &mut p);
            Ok(Track::constant(p))
        }
        ShapeGeom::PolyStar { path, center, rotate, anim, .. } => {
            let xform = build_translate_rotate_track(center, rotate);
            let base_track = if let Some(spec) = anim {
                let mut times = Vec::new();
                spec.points.collect_key_times(&mut times);
                spec.outer_radius.collect_key_times(&mut times);
                spec.inner_radius.collect_key_times(&mut times);
                spec.outer_round.collect_key_times(&mut times);
                spec.inner_round.collect_key_times(&mut times);
                if let Some(rc) = &spec.round_corners {
                    rc.collect_key_times(&mut times);
                }
                if times.is_empty() {
                    times.push(0.0);
                }
                rune_core::sort::small_sort_unstable_by(&mut times, |a, b| a.total_cmp(b).is_lt());
                times.dedup_by(|a, b| (*a - *b).abs() <= 1e-4);
                cap_times_preserving_span(&mut times, ctx.limits.max_keyframes);
                let keys: Vec<TrackKey<Path>> = times
                    .into_iter()
                    .map(|t| TrackKey::new(t, spec.sample_path(t as f64, ctx.flatten_scale)))
                    .collect();
                Track::try_from_keys(keys)
                    .unwrap_or_else(|| Track::constant(spec.sample_path(0.0, ctx.flatten_scale)))
            } else {
                let mut base = path.clone();
                if rev {
                    reverse_path_winding(&mut base);
                }
                Track::constant(base)
            };
            transform_path_track(&base_track, &xform, ctx)
        }
    }
}

/// Emits a single compound-filled [`VectorShape`] covering every geometry before `paint_idx`.
pub(super) fn emit_compound_fill(
    geoms: &mut [(usize, ShapeGeom, bool, bool)],
    paint_idx: usize,
    round_radius: Option<&Track<f32>>,
    trim: Option<&TrimSpec>,
    fill: VectorFill,
    out: &mut Vec<VectorNode>,
    ctx: &mut LowerCtx<'_>,
) -> Result<(), LottieError> {
    let mut all_static = true;
    for (g_idx, geom, emitted, _) in geoms.iter_mut() {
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
        *emitted = true;
        if !geom_is_static(geom) {
            all_static = false;
        }
    }
    if all_static {
        let mut combined = Path::new();
        for (g_idx, geom, _, rev) in geoms.iter() {
            if *g_idx < paint_idx {
                append_static_geom(geom, *rev, &mut combined);
            }
        }
        let in_verts = path_vertex_count(&combined);
        let area = Area::new(&combined, fill.rule);
        let extra = area.vertex_count().saturating_sub(in_verts);
        if extra > 0 {
            ctx.count_vertices(extra)?;
        }
        let mut shape = VectorShape::area(area).fill(fill);
        attach_paint_ext(&mut shape, trim, None);
        out.push(VectorNode::Shape(shape));
        return Ok(());
    }
    let mut tracks = Vec::new();
    for (g_idx, geom, _, rev) in geoms.iter() {
        if *g_idx < paint_idx {
            tracks.push(geom_to_path_track(geom, *rev, round_radius, ctx)?);
        }
    }
    if let Some(combined) = combine_path_tracks(tracks, ctx)? {
        let mut shape = VectorShape::morph(MorphPath::from_track_paired(combined)).fill(fill);
        attach_paint_ext(&mut shape, trim, None);
        out.push(VectorNode::Shape(shape));
    }
    Ok(())
}

/// Emits a single compound-stroked [`VectorShape`] combining all preceding geometries in forward
/// order so `tm` with `m: 2` (Individually) trims them sequentially one after another.
pub(super) fn emit_compound_stroke(
    geoms: &mut [(usize, ShapeGeom, bool, bool)],
    paint_idx: usize,
    round_radius: Option<&Track<f32>>,
    ps: ParsedStroke,
    out: &mut Vec<VectorNode>,
    ctx: &mut LowerCtx<'_>,
) -> Result<(), LottieError> {
    let mut all_static = true;
    for (g_idx, geom, emitted, _) in geoms.iter_mut() {
        if *g_idx >= paint_idx {
            continue;
        }
        ctx.count_shape()?;
        if *emitted {
            let (verts, keys) = geom_cost(geom);
            if verts > 0 { ctx.count_vertices(verts)?; }
            if keys > 0 { ctx.count_keyframes(keys)?; }
        }
        *emitted = true;
        if !geom_is_static(geom) {
            all_static = false;
        }
    }
    let mut shape = if all_static {
        let mut combined = Path::new();
        for (g_idx, geom, _, rev) in geoms.iter() {
            if *g_idx < paint_idx {
                append_static_geom(geom, *rev, &mut combined);
            }
        }
        VectorShape::path(combined)
    } else {
        let mut tracks = Vec::new();
        for (g_idx, geom, _, rev) in geoms.iter() {
            if *g_idx < paint_idx {
                tracks.push(geom_to_path_track(geom, *rev, round_radius, ctx)?);
            }
        }
        let Some(combined) = combine_path_tracks(tracks, ctx)? else {
            return Ok(());
        };
        VectorShape::morph(MorphPath::from_track_paired(combined))
    };
    shape = shape.stroke(ps.stroke.clone());
    attach_paint_ext(&mut shape, None, Some(&ps));
    out.push(VectorNode::Shape(shape));
    Ok(())
}

const ROT_STEP_RAD: f32 = std::f32::consts::PI / 16.0;
const SKEW_STEP_RAD: f32 = 0.1;
const MAX_XFORM_SUBDIVS: usize = 64;

/// Subdivides animated transform segments whose rotation or skew changes so linearly morphing
/// transformed path vertices follows the arc instead of collapsing through the origin.
fn subdivide_rotating_xform(
    xform: &Track<Transform2D>,
    ctx: &mut LowerCtx<'_>,
) -> Result<Option<Track<Transform2D>>, LottieError> {
    let owned_keys: Vec<TrackKey<Transform2D>>;
    let keys: Vec<&TrackKey<Transform2D>> = if xform.is_eval() {
        let mut times = Vec::new();
        xform.collect_key_times(&mut times);
        rune_core::sort::small_sort_unstable_by(&mut times, |a, b| a.total_cmp(b).is_lt());
        times.dedup_by(|a, b| (*a - *b).abs() <= 1e-4);
        cap_times_preserving_span(&mut times, ctx.limits.max_keyframes);
        owned_keys = times.into_iter().map(|t| TrackKey::new(t, xform.sample(t as f64))).collect();
        owned_keys.iter().collect()
    } else {
        xform.iter_keys().collect()
    };
    if keys.len() < 2 {
        return Ok(None);
    }
    let mut seg_steps: Vec<usize> = Vec::with_capacity(keys.len() - 1);
    let mut any_subdiv = false;
    for w in keys.windows(2) {
        let (k0, k1) = (w[0], w[1]);
        if matches!(k0.easing, TrackEasing::Hold) || k1.time <= k0.time + 1e-4 {
            seg_steps.push(1);
            continue;
        }
        let d_rot = (k1.value.rotate - k0.value.rotate).abs();
        let d_skew = (k1.value.skew[0] - k0.value.skew[0])
            .abs()
            .max((k1.value.skew[1] - k0.value.skew[1]).abs());
        let rot_steps = if d_rot.is_finite() && d_rot > 1e-2 {
            (d_rot / ROT_STEP_RAD).ceil().min(MAX_XFORM_SUBDIVS as f32) as usize
        } else {
            1
        };
        let skew_steps = if d_skew.is_finite() && d_skew > 1e-2 {
            (d_skew / SKEW_STEP_RAD).ceil().min(MAX_XFORM_SUBDIVS as f32) as usize
        } else {
            1
        };
        let mut steps = rot_steps.max(skew_steps).clamp(1, MAX_XFORM_SUBDIVS);
        if (steps > 1 && !matches!(k0.easing, TrackEasing::Linear)) || xform.is_eval() {
            steps = steps.max(16);
        }
        if steps > 1 {
            any_subdiv = true;
        }
        seg_steps.push(steps);
    }
    if !any_subdiv {
        return Ok(None);
    }
    let mut budget = ctx.limits.max_keyframes.saturating_sub(keys.len());
    let n_curved = seg_steps.iter().filter(|&&s| s > 1).count();
    let per_seg_cap = budget.checked_div(n_curved).unwrap_or(0);
    if per_seg_cap == 0 {
        return Ok(None);
    }
    let mut out = Vec::with_capacity(
        keys.len().saturating_add(budget.min(n_curved.saturating_mul(MAX_XFORM_SUBDIVS))),
    );
    let mut extra = 0usize;
    for (w, &desired) in keys.windows(2).zip(&seg_steps) {
        let (k0, k1) = (w[0], w[1]);
        let steps = if desired > 1 {
            let add = (desired - 1).min(per_seg_cap).min(budget);
            budget -= add;
            extra += add;
            add + 1
        } else {
            1
        };
        if steps == 1 {
            out.push(TrackKey::with_easing(k0.time, k0.value, k0.easing));
        } else {
            let t0 = k0.time as f64;
            let span = (k1.time as f64) - t0;
            for i in 0..steps {
                let t = t0 + span * (i as f64 / steps as f64);
                out.push(TrackKey::with_easing(t as f32, xform.sample(t), TrackEasing::Linear));
            }
        }
    }
    if let Some(last) = keys.last() {
        out.push(TrackKey::with_easing(last.time, last.value, last.easing));
    }
    if extra > 0 {
        ctx.count_keyframes(extra)?;
    }
    Ok(Track::try_from_keys(out))
}

/// Lifts geometries collected from a nested shape group (or repeater copy) into the enclosing
/// group's coordinate space so outer `fl`/`gf`/`st`/`gs` items paint them with outer-space
/// gradient coordinates, stroke widths, and shared compound fill rules.
pub(super) fn lift_group_geoms(
    sub_geoms: Vec<GeomEntry>,
    parent_idx: usize,
    xform: &Track<Transform2D>,
    out: &mut Vec<GeomEntry>,
    ctx: &mut LowerCtx<'_>,
) -> Result<(), LottieError> {
    if xform.is_constant() {
        let m = xform.sample(0.0).to_affine();
        if !m.is_finite() {
            return Ok(());
        }
        if m.is_identity() {
            out.extend(sub_geoms.into_iter().map(|(_, g, e, r)| (parent_idx, g, e, r)));
            return Ok(());
        }
        let axis_pos = m.is_axis_aligned_positive();
        let uniform = (m.0[0] - m.0[3]).abs() <= 1e-6;
        for (_, geom, emitted, rev) in sub_geoms {
            if axis_pos
                && let ShapeGeom::StaticRect { rect, radii, ref points, vertices, .. } = geom
                && (radii == [0.0; 4] || uniform)
            {
                let [a, _, _, d, tx, ty] = m.0;
                let new_rect = [rect[0] * a + tx, rect[1] * d + ty, rect[2] * a, rect[3] * d];
                let new_radii = radii.map(|r| r * a);
                if new_rect.iter().chain(&new_radii).all(|v| v.is_finite()) {
                    let new_points = points.iter().map(|&p| m.transform_point(p)).collect();
                    out.push((
                        parent_idx,
                        ShapeGeom::StaticRect {
                            rect: new_rect,
                            radii: new_radii,
                            points: new_points,
                            areas: AreaCache::default(),
                            vertices,
                        },
                        emitted,
                        rev,
                    ));
                    continue;
                }
            }
            let before_verts = ctx.vertices_seen;
            let (base_verts, _) = geom_cost(&geom);
            let corners = match &geom {
                ShapeGeom::Path { corners: Some(ct), .. } => Some(Box::new(ct.transformed_affine(m))),
                _ => None,
            };
            let track = geom_to_path_track(&geom, rev, None, ctx)?;
            let transformed = transform_path_track(&track, xform, ctx)?;
            let charged = base_verts.max(ctx.vertices_seen.saturating_sub(before_verts));
            out.push((
                parent_idx,
                ShapeGeom::Path { track: transformed, corners, areas: AreaCache::default(), charged },
                emitted,
                false,
            ));
        }
        return Ok(());
    }

    let sampled = subdivide_rotating_xform(xform, ctx)?;
    let eff_xform = sampled.as_ref().unwrap_or(xform);
    for (_, geom, emitted, rev) in sub_geoms {
        let before_verts = ctx.vertices_seen;
        let (base_verts, _) = geom_cost(&geom);
        let corners = match &geom {
            ShapeGeom::Path { corners: Some(ct), .. } => {
                Some(Box::new(ct.transformed_track(eff_xform, ctx.limits.max_keyframes)))
            }
            _ => None,
        };
        let track = geom_to_path_track(&geom, rev, None, ctx)?;
        let transformed = transform_path_track(&track, eff_xform, ctx)?;
        let charged = base_verts.saturating_add(ctx.vertices_seen.saturating_sub(before_verts));
        out.push((
            parent_idx,
            ShapeGeom::Path { track: transformed, corners, areas: AreaCache::default(), charged },
            emitted,
            false,
        ));
    }
    Ok(())
}

/// Lifts geometries by a constant arbitrary [`Affine2`] (used when a nested group has a non-zero
/// `skew_axis` that cannot be stored directly in `Transform2D`).
pub(super) fn lift_group_geoms_affine(
    sub_geoms: Vec<GeomEntry>,
    parent_idx: usize,
    m: Affine2,
    out: &mut Vec<GeomEntry>,
    ctx: &mut LowerCtx<'_>,
) -> Result<(), LottieError> {
    if !m.is_finite() {
        return Ok(());
    }
    for (_, geom, emitted, rev) in sub_geoms {
        let before = ctx.vertices_seen;
        let (base_verts, _) = geom_cost(&geom);
        let track = geom_to_path_track(&geom, rev, None, ctx)?;
        let transformed = if track.is_constant() {
            Track::constant(transform_path(&track.sample(0.0), m))
        } else {
            let keys: Vec<TrackKey<Path>> = track
                .iter_keys()
                .map(|k| TrackKey::with_easing(k.time, transform_path(&k.value, m), k.easing))
                .collect();
            Track::try_from_keys(keys)
                .unwrap_or_else(|| Track::constant(transform_path(&track.sample(0.0), m)))
        };
        let corners = match &geom {
            ShapeGeom::Path { corners: Some(ct), .. } => Some(Box::new(ct.transformed_affine(m))),
            _ => None,
        };
        let charged = base_verts.max(ctx.vertices_seen.saturating_sub(before));
        out.push((parent_idx, ShapeGeom::Path { track: transformed, corners, areas: AreaCache::default(), charged }, emitted, false));
    }
    Ok(())
}

/// Wraps non-empty lowered child nodes in a named [`VectorGroup`].
pub(super) fn build_group_node(
    item: &JsonObj,
    gx: LottieTransform,
    go: Track<f32>,
    sub_nodes: Vec<VectorNode>,
) -> Option<VectorNode> {
    if sub_nodes.is_empty() {
        return None;
    }
    let mut g = if needs_exact_lottie_xform(&gx) {
        let mut g = VectorGroup::new().opacity(go);
        g.ext = Some(Box::new(GroupExt {
            xform: Some(TransformChain(vec![Arc::new(gx)])),
            ..Default::default()
        }));
        g
    } else {
        VectorGroup::new().transform(lottie_transform_to_track(&gx)).opacity(go)
    };
    if let Some(nm) = field_str(item, "nm") {
        g = g.name(nm);
    }
    for n in sub_nodes {
        g.push(n);
    }
    Some(VectorNode::Group(g))
}

/// Bakes a group's `rd` (round corners) radius into unrounded animated `rc` geometries before
/// exporting them to an enclosing group.
pub(super) fn apply_round_radius(geoms: &mut [GeomEntry], round_radius: &Track<f32>) {
    for (_, geom, _, _) in geoms {
        if let ShapeGeom::Rect { radius, .. } = geom
            && radius.is_constant()
            && radius.sample(0.0) <= 0.0
        {
            *radius = round_radius.clone();
        }
    }
}
