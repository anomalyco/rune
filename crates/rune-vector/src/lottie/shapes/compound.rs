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
use crate::scene::VectorNode;
use crate::style::{VectorFill, VectorPaint};
use crate::track::{Track, TrackKey};
use crate::transform::Transform2D;
use crate::VectorShape;

use super::{ShapeGeom, geom_cost};

const OPAQUE_EPS: f32 = 1.0 - 1e-4;

fn fill_is_opaque(fill: &VectorFill) -> bool {
    let op_ok = if let Some(&o) = fill.opacity.as_constant() {
        o >= OPAQUE_EPS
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
        ShapeGeom::PolyStar { center, rotate, .. } => center.is_constant() && rotate.is_constant(),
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
                if rev {
                    pts.reverse();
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
        ShapeGeom::PolyStar { path, center, rotate, .. } => {
            let mut base = path.clone();
            if rev {
                reverse_path_winding(&mut base);
            }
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
            transform_path_track(&Track::constant(base), &xform, ctx)
        }
    }
}

/// Emits a single compound-filled [`VectorShape`] covering every geometry before `paint_idx`.
pub(super) fn emit_compound_fill(
    geoms: &mut [(usize, ShapeGeom, bool, bool)],
    paint_idx: usize,
    round_radius: Option<&Track<f32>>,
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
        out.push(VectorNode::Shape(VectorShape::area(area).fill(fill)));
        return Ok(());
    }
    let mut tracks = Vec::new();
    for (g_idx, geom, _, rev) in geoms.iter() {
        if *g_idx < paint_idx {
            tracks.push(geom_to_path_track(geom, *rev, round_radius, ctx)?);
        }
    }
    if let Some(combined) = combine_path_tracks(tracks, ctx)? {
        let shape = VectorShape::morph(MorphPath::from_track_paired(combined)).fill(fill);
        out.push(VectorNode::Shape(shape));
    }
    Ok(())
}
