//! Lower additive masks and track-matte geometry into animated paths.

use rune_json::Value;

use rune_shape::Path;
use crate::{
    MAX_GROUP_DEPTH, Track, TrackEasing, TrackKey, Transform2D, VectorClip, ellipse_path,
    rounded_rect_path, transform_path,
};
use crate::lottie::anim::{
    LowerCtx, TimeMap, parse_path_track, parse_scalar_track, parse_vec2_track, path_vertex_count,
};
use crate::lottie::compose::parse_transform;
use crate::lottie::limits::{LottieError, LottieWarningKind};
use crate::lottie::parse::{JsonObj, field_array, field_bool, field_f32, field_i64, field_str, obj_get};

use super::find_group_transform;

const KEY_TIME_EPS: f64 = 1e-4;

/// Classifies how `track` behaves on the half-open interval `[t0, t1)` (`t1 > t0`).
///
/// - `Some(TrackEasing::Hold)` when `track` is constant across `[t0, t1)` (it may still jump at `t1`).
/// - `Some(TrackEasing::Linear)` when `track` varies linearly across `[t0, t1)`.
/// - `Some(e)` when `[t0, t1]` matches an exact keyframe span of `track` with outgoing easing `e`.
/// - `None` when `[t0, t1)` is a strict sub-interval of a non-linear keyframe span.
pub(in crate::lottie) fn segment_easing_at<T: PartialEq>(
    track: &Track<T>,
    t0: f64,
    t1: f64,
) -> Option<TrackEasing> {
    if track.is_constant() {
        return Some(TrackEasing::Hold);
    }
    let mut iter = track.iter_keys();
    let first = iter.next()?;
    if t1 <= first.time as f64 + KEY_TIME_EPS {
        return Some(TrackEasing::Hold);
    }
    let mut prev = first;
    let mut next_opt = None;
    for k in iter {
        if (k.time as f64) <= t0 + KEY_TIME_EPS {
            prev = k;
        } else {
            next_opt = Some(k);
            break;
        }
    }
    let Some(next) = next_opt else {
        return Some(TrackEasing::Hold);
    };
    if matches!(prev.easing, TrackEasing::Hold) || prev.value == next.value {
        return Some(TrackEasing::Hold);
    }
    if matches!(prev.easing, TrackEasing::Linear) {
        return Some(TrackEasing::Linear);
    }
    if (prev.time as f64 - t0).abs() <= KEY_TIME_EPS
        && (next.time as f64 - t1).abs() <= KEY_TIME_EPS
    {
        Some(prev.easing)
    } else {
        None
    }
}

/// Combines per-channel `segment_easing_at` results across one interval `[t0, t1)`.
///
/// Returns `Some(Hold)` when every channel holds, `Some(e)` when every non-holding channel agrees
/// on `e`, and `None` when channels disagree or any channel is a partial non-linear span.
pub(in crate::lottie) fn merge_segment_easings(
    easings: impl IntoIterator<Item = Option<TrackEasing>>,
) -> Option<TrackEasing> {
    let mut active: Option<TrackEasing> = None;
    for e in easings {
        let e = e?;
        if matches!(e, TrackEasing::Hold) {
            continue;
        }
        match active {
            None => active = Some(e),
            Some(prev) if prev == e => {}
            Some(_) => return None,
        }
    }
    Some(active.unwrap_or(TrackEasing::Hold))
}

pub(super) fn extract_layer_mask(
    layer: &JsonObj,
    time: TimeMap,
    ctx: &mut LowerCtx<'_>,
) -> Result<Option<VectorClip>, LottieError> {
    let Some(masks) = field_array(layer, "masksProperties") else {
        return Ok(None);
    };
    ctx.count_walk_steps(masks.len())?;
    let mut first_clip: Option<VectorClip> = None;
    for mv in masks {
        let Some(m) = mv.as_object() else { continue };
        let mode = field_str(m, "mode").unwrap_or("a");
        if mode == "n" {
            continue;
        }
        let inv = field_bool(m, "inv");
        if mode == "a" && !inv && first_clip.is_none() {
            let path = parse_path_track(obj_get(m, "pt"), false, time, ctx)?;
            first_clip = Some(VectorClip::new(path));
        } else {
            ctx.warn(
                LottieWarningKind::UnsupportedMaskMode,
                "non-additive, inverted, or stacked masks degrade to primary additive clip",
            );
        }
    }
    Ok(first_clip)
}

/// Extracts all outlines from a track-matte source layer transformed by its own `ks` transform
/// (callers then apply the matte layer's parent chain to reach composition space).
pub(super) fn extract_matte_path(
    matte_layer: &JsonObj,
    time: TimeMap,
    ctx: &mut LowerCtx<'_>,
) -> Result<Option<Track<Path>>, LottieError> {
    let (matte_xform, _) = parse_transform(obj_get(matte_layer, "ks"), time, ctx)?;
    let ty = field_i64(matte_layer, "ty").unwrap_or(-1);
    let local_path: Option<Track<Path>> = match ty {
        1 => {
            let sw = field_f32(matte_layer, "sw").unwrap_or(0.0);
            let sh = field_f32(matte_layer, "sh").unwrap_or(0.0);
            if sw > 0.0 && sh > 0.0 {
                Some(Track::constant(rounded_rect_path([0.0, 0.0, sw, sh], [0.0; 4])))
            } else {
                None
            }
        }
        4 => {
            if let Some(shapes) = field_array(matte_layer, "shapes") {
                extract_shape_paths(shapes, time, 0, ctx)?
            } else {
                None
            }
        }
        _ => None,
    };
    let Some(local) = local_path else {
        return Ok(None);
    };
    Ok(Some(transform_path_track(&local, &matte_xform, ctx)?))
}

fn extract_shape_paths(
    items: &[Value],
    time: TimeMap,
    depth: usize,
    ctx: &mut LowerCtx<'_>,
) -> Result<Option<Track<Path>>, LottieError> {
    if depth >= MAX_GROUP_DEPTH / 2 {
        return Ok(None);
    }
    ctx.count_walk_steps(items.len())?;
    let mut tracks: Vec<Track<Path>> = Vec::new();
    for iv in items {
        let Some(item) = iv.as_object() else { continue };
        if field_bool(item, "hd") {
            continue;
        }
        match field_str(item, "ty").unwrap_or("") {
            "sh" => {
                let rev = field_i64(item, "d").unwrap_or(1) == 3;
                tracks.push(parse_path_track(obj_get(item, "ks"), rev, time, ctx)?);
            }
            "rc" => {
                let c = parse_vec2_track(obj_get(item, "p"), [0.0, 0.0], 1.0, time, ctx)?;
                let s = parse_vec2_track(obj_get(item, "s"), [0.0, 0.0], 1.0, time, ctx)?;
                let r = parse_scalar_track(obj_get(item, "r"), 0.0, 1.0, time, ctx)?;
                let rev = field_i64(item, "d").unwrap_or(1) == 3;
                tracks.push(sample_rect_to_path(&c, &s, &r, rev, ctx)?);
            }
            "el" => {
                let c = parse_vec2_track(obj_get(item, "p"), [0.0, 0.0], 1.0, time, ctx)?;
                let r = parse_vec2_track(obj_get(item, "s"), [0.0, 0.0], 0.5, time, ctx)?;
                let rev = field_i64(item, "d").unwrap_or(1) == 3;
                tracks.push(sample_ellipse_to_path(&c, &r, rev, ctx)?);
            }
            "gr" => {
                if let Some(sub) = field_array(item, "it") {
                    let group_xform = find_group_transform(sub, time, ctx)?.0;
                    if let Some(inner) = extract_shape_paths(sub, time, depth + 1, ctx)? {
                        tracks.push(transform_path_track(&inner, &group_xform, ctx)?);
                    }
                }
            }
            _ => {}
        }
    }
    combine_path_tracks(tracks, ctx)
}

#[inline]
pub(in crate::lottie) fn reverse_path_winding(path: &mut Path) {
    for sub in &mut path.subpaths {
        sub.points.reverse();
    }
}

/// Concatenates multiple `Track<Path>` outlines into a single compound `Track<Path>`, preserving
/// hold keyframes and shared segment easings.
pub(in crate::lottie) fn combine_path_tracks(
    mut tracks: Vec<Track<Path>>,
    ctx: &mut LowerCtx<'_>,
) -> Result<Option<Track<Path>>, LottieError> {
    if tracks.is_empty() {
        return Ok(None);
    }
    if tracks.len() == 1 {
        return Ok(tracks.pop());
    }
    let eval_at = |t: f64| {
        let mut combined = Path::new();
        for tr in &tracks {
            combined.subpaths.extend(tr.sample(t).subpaths);
        }
        combined
    };
    if tracks.iter().all(Track::is_constant) {
        return Ok(Some(Track::constant(eval_at(0.0))));
    }
    let mut times: Vec<f32> = tracks
        .iter()
        .flat_map(|tr| tr.iter_keys().map(|k| k.time))
        .collect();
    if times.is_empty() {
        times.push(0.0);
    }
    rune_core::sort::small_sort_unstable_by(&mut times, |a, b| a.total_cmp(b).is_lt());
    times.dedup_by(|a, b| (*a - *b).abs() <= 1e-4);
    times.truncate(ctx.limits.max_keyframes);
    let mut keys: Vec<TrackKey<Path>> = Vec::with_capacity(times.len());
    for (idx, &t) in times.iter().enumerate() {
        let t0 = t as f64;
        let p0 = eval_at(t0);
        if idx > 0 {
            ctx.count_vertices(path_vertex_count(&p0))?;
        }
        let Some(&next_t) = times.get(idx + 1) else {
            keys.push(TrackKey::new(t, p0));
            continue;
        };
        let t1 = next_t as f64;
        let easing = merge_segment_easings(tracks.iter().map(|tr| segment_easing_at(tr, t0, t1)))
            .unwrap_or(TrackEasing::Linear);
        keys.push(TrackKey::with_easing(t, p0, easing));
        if !matches!(easing, TrackEasing::Hold) && keys.len() + 1 < ctx.limits.max_keyframes {
            let any_hold_jump = tracks.iter().any(|tr| {
                matches!(segment_easing_at(tr, t0, t1), Some(TrackEasing::Hold))
                    && tr.sample(t0) != tr.sample(t1)
            });
            if any_hold_jump {
                let mut pre = Path::new();
                for tr in &tracks {
                    let is_hold = matches!(segment_easing_at(tr, t0, t1), Some(TrackEasing::Hold));
                    let sample_t = if is_hold { t0 } else { t1 };
                    pre.subpaths.extend(tr.sample(sample_t).subpaths);
                }
                ctx.count_vertices(path_vertex_count(&pre))?;
                keys.push(TrackKey::with_easing(next_t, pre, TrackEasing::Hold));
            }
        }
    }
    Ok(Some(
        Track::try_from_keys(keys).unwrap_or_else(|| Track::constant(eval_at(0.0))),
    ))
}

pub(in crate::lottie) fn sample_rect_to_path(
    center: &Track<[f32; 2]>,
    size: &Track<[f32; 2]>,
    radius: &Track<f32>,
    reverse: bool,
    ctx: &mut LowerCtx<'_>,
) -> Result<Track<Path>, LottieError> {
    let eval = |t: f64| {
        let c = center.sample(t);
        let s = size.sample(t);
        let r = radius.sample(t).max(0.0);
        let mut p = rounded_rect_path([c[0] - s[0] * 0.5, c[1] - s[1] * 0.5, s[0], s[1]], [r; 4]);
        if reverse {
            reverse_path_winding(&mut p);
        }
        p
    };
    if center.is_constant() && size.is_constant() && radius.is_constant() {
        let p = eval(0.0);
        ctx.count_vertices(path_vertex_count(&p))?;
        return Ok(Track::constant(p));
    }
    let mut times: Vec<f32> = center
        .iter_keys()
        .map(|k| k.time)
        .chain(size.iter_keys().map(|k| k.time))
        .chain(radius.iter_keys().map(|k| k.time))
        .collect();
    rune_core::sort::small_sort_unstable_by(&mut times, |a, b| a.total_cmp(b).is_lt());
    times.dedup_by(|a, b| (*a - *b).abs() <= 1e-4);
    times.truncate(ctx.limits.max_keyframes);
    let mut keys: Vec<TrackKey<Path>> = Vec::with_capacity(times.len());
    for (idx, &t) in times.iter().enumerate() {
        let p = eval(t as f64);
        ctx.count_vertices(path_vertex_count(&p))?;
        let easing = times
            .get(idx + 1)
            .and_then(|&nt| {
                let (t0, t1) = (t as f64, nt as f64);
                merge_segment_easings([
                    segment_easing_at(center, t0, t1),
                    segment_easing_at(size, t0, t1),
                    segment_easing_at(radius, t0, t1),
                ])
            })
            .unwrap_or(TrackEasing::Linear);
        keys.push(TrackKey::with_easing(t, p, easing));
    }
    Ok(Track::try_from_keys(keys).unwrap_or_else(|| Track::constant(eval(0.0))))
}

pub(in crate::lottie) fn sample_ellipse_to_path(
    center: &Track<[f32; 2]>,
    radius: &Track<[f32; 2]>,
    reverse: bool,
    ctx: &mut LowerCtx<'_>,
) -> Result<Track<Path>, LottieError> {
    let eval = |t: f64| {
        let mut p = ellipse_path(center.sample(t), radius.sample(t));
        if reverse {
            reverse_path_winding(&mut p);
        }
        p
    };
    if center.is_constant() && radius.is_constant() {
        let p = eval(0.0);
        ctx.count_vertices(path_vertex_count(&p))?;
        return Ok(Track::constant(p));
    }
    let mut times: Vec<f32> = center
        .iter_keys()
        .map(|k| k.time)
        .chain(radius.iter_keys().map(|k| k.time))
        .collect();
    rune_core::sort::small_sort_unstable_by(&mut times, |a, b| a.total_cmp(b).is_lt());
    times.dedup_by(|a, b| (*a - *b).abs() <= 1e-4);
    times.truncate(ctx.limits.max_keyframes);
    let mut keys: Vec<TrackKey<Path>> = Vec::with_capacity(times.len());
    for (idx, &t) in times.iter().enumerate() {
        let p = eval(t as f64);
        ctx.count_vertices(path_vertex_count(&p))?;
        let easing = times
            .get(idx + 1)
            .and_then(|&nt| {
                let (t0, t1) = (t as f64, nt as f64);
                merge_segment_easings([
                    segment_easing_at(center, t0, t1),
                    segment_easing_at(radius, t0, t1),
                ])
            })
            .unwrap_or(TrackEasing::Linear);
        keys.push(TrackKey::with_easing(t, p, easing));
    }
    Ok(Track::try_from_keys(keys).unwrap_or_else(|| Track::constant(eval(0.0))))
}

pub(in crate::lottie) fn transform_path_track(
    path: &Track<Path>,
    xform: &Track<Transform2D>,
    ctx: &mut LowerCtx<'_>,
) -> Result<Track<Path>, LottieError> {
    if xform.is_constant() {
        let m = xform.sample(0.0).to_affine();
        if m.is_identity() {
            return Ok(path.clone());
        }
        if path.is_constant() {
            return Ok(Track::constant(transform_path(&path.sample(0.0), m)));
        }
        let keys: Vec<TrackKey<Path>> = path
            .iter_keys()
            .map(|k| TrackKey::with_easing(k.time, transform_path(&k.value, m), k.easing))
            .collect();
        return Ok(Track::try_from_keys(keys)
            .unwrap_or_else(|| Track::constant(transform_path(&path.sample(0.0), m))));
    }
    if path.is_constant() {
        let p = path.sample(0.0);
        let p_verts = path_vertex_count(&p);
        let mut keys: Vec<TrackKey<Path>> = Vec::with_capacity(xform.key_count());
        for (idx, k) in xform.iter_keys().enumerate() {
            if idx > 0 {
                ctx.count_vertices(p_verts)?;
            }
            keys.push(TrackKey::with_easing(
                k.time,
                transform_path(&p, k.value.to_affine()),
                k.easing,
            ));
        }
        return Ok(Track::try_from_keys(keys).unwrap_or_else(|| {
            Track::constant(transform_path(&p, xform.sample(0.0).to_affine()))
        }));
    }
    let mut times: Vec<f32> = path
        .iter_keys()
        .map(|k| k.time)
        .chain(xform.iter_keys().map(|k| k.time))
        .collect();
    if times.is_empty() {
        times.push(0.0);
    }
    rune_core::sort::small_sort_unstable_by(&mut times, |a, b| a.total_cmp(b).is_lt());
    times.dedup_by(|a, b| (*a - *b).abs() <= 1e-4);
    times.truncate(ctx.limits.max_keyframes);
    let extra_keys = times.len().saturating_sub(path.key_count() + xform.key_count());
    if extra_keys > 0 {
        ctx.count_keyframes(extra_keys)?;
    }
    let mut keys: Vec<TrackKey<Path>> = Vec::with_capacity(times.len());
    for (idx, &t) in times.iter().enumerate() {
        let t0 = t as f64;
        let p0 = path.sample(t0);
        if idx > 0 {
            ctx.count_vertices(path_vertex_count(&p0))?;
        }
        let m0 = xform.sample(t0).to_affine();
        let Some(&next_t) = times.get(idx + 1) else {
            keys.push(TrackKey::new(t, transform_path(&p0, m0)));
            continue;
        };
        let t1 = next_t as f64;
        let pe = segment_easing_at(path, t0, t1);
        let xe = segment_easing_at(xform, t0, t1);
        let p_hold = matches!(pe, Some(TrackEasing::Hold));
        let x_hold = matches!(xe, Some(TrackEasing::Hold));
        let easing = merge_segment_easings([pe, xe]).unwrap_or(TrackEasing::Linear);
        keys.push(TrackKey::with_easing(t, transform_path(&p0, m0), easing));
        if keys.len() + 1 < ctx.limits.max_keyframes {
            if p_hold && !x_hold && path.sample(t1) != p0 {
                let m1 = xform.sample(t1).to_affine();
                ctx.count_vertices(path_vertex_count(&p0))?;
                keys.push(TrackKey::with_easing(next_t, transform_path(&p0, m1), TrackEasing::Hold));
            } else if x_hold && !p_hold {
                let m1 = xform.sample(t1).to_affine();
                if m1 != m0 {
                    let p1 = path.sample(t1);
                    ctx.count_vertices(path_vertex_count(&p1))?;
                    keys.push(TrackKey::with_easing(
                        next_t,
                        transform_path(&p1, m0),
                        TrackEasing::Hold,
                    ));
                }
            }
        }
    }
    Ok(Track::try_from_keys(keys).unwrap_or_else(|| {
        Track::constant(transform_path(&path.sample(0.0), xform.sample(0.0).to_affine()))
    }))
}
