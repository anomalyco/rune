//! Lower additive masks and track-matte geometry into animated paths.

use rune_json::Value;

use crate::shape::Path;
use crate::vector::{
    MAX_GROUP_DEPTH, Track, TrackKey, Transform2D, VectorClip, ellipse_path, rounded_rect_path,
    transform_path,
};
use crate::vector::lottie::anim::{
    LowerCtx, TimeMap, parse_path_track, parse_scalar_track, parse_vec2_track, path_vertex_count,
};
use crate::vector::lottie::compose::parse_transform;
use crate::vector::lottie::limits::{LottieError, LottieWarningKind};
use crate::vector::lottie::parse::{JsonObj, field_array, field_bool, field_f32, field_i64, field_str, obj_get};

use super::find_group_transform;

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

/// Extracts a primary path from a track-matte source layer transformed into parent space.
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
                extract_first_shape_path(shapes, time, 0, ctx)?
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

fn extract_first_shape_path(
    items: &[Value],
    time: TimeMap,
    depth: usize,
    ctx: &mut LowerCtx<'_>,
) -> Result<Option<Track<Path>>, LottieError> {
    if depth >= MAX_GROUP_DEPTH / 2 {
        return Ok(None);
    }
    ctx.count_walk_steps(items.len())?;
    for iv in items {
        let Some(item) = iv.as_object() else { continue };
        if field_bool(item, "hd") {
            continue;
        }
        match field_str(item, "ty").unwrap_or("") {
            "sh" => {
                let rev = field_i64(item, "d").unwrap_or(1) == 3;
                return Ok(Some(parse_path_track(obj_get(item, "ks"), rev, time, ctx)?));
            }
            "rc" => {
                let c = parse_vec2_track(obj_get(item, "p"), [0.0, 0.0], 1.0, time, ctx)?;
                let s = parse_vec2_track(obj_get(item, "s"), [0.0, 0.0], 1.0, time, ctx)?;
                let r = parse_scalar_track(obj_get(item, "r"), 0.0, 1.0, time, ctx)?;
                let p = sample_rect_to_path(&c, &s, &r, ctx)?;
                return Ok(Some(p));
            }
            "el" => {
                let c = parse_vec2_track(obj_get(item, "p"), [0.0, 0.0], 1.0, time, ctx)?;
                let r = parse_vec2_track(obj_get(item, "s"), [0.0, 0.0], 0.5, time, ctx)?;
                let p = sample_ellipse_to_path(&c, &r, ctx)?;
                return Ok(Some(p));
            }
            "gr" => {
                if let Some(sub) = field_array(item, "it") {
                    let group_xform = find_group_transform(sub, time, ctx)?.0;
                    if let Some(inner) = extract_first_shape_path(sub, time, depth + 1, ctx)? {
                        return Ok(Some(transform_path_track(&inner, &group_xform, ctx)?));
                    }
                }
            }
            _ => {}
        }
    }
    Ok(None)
}

fn sample_rect_to_path(
    center: &Track<[f32; 2]>,
    size: &Track<[f32; 2]>,
    radius: &Track<f32>,
    ctx: &mut LowerCtx<'_>,
) -> Result<Track<Path>, LottieError> {
    let eval = |t: f64| {
        let c = center.sample(t);
        let s = size.sample(t);
        let r = radius.sample(t).max(0.0);
        rounded_rect_path([c[0] - s[0] * 0.5, c[1] - s[1] * 0.5, s[0], s[1]], [r; 4])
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
    crate::sort::small_sort_unstable_by(&mut times, |a, b| a.total_cmp(b).is_lt());
    times.dedup_by(|a, b| (*a - *b).abs() <= 1e-4);
    times.truncate(ctx.limits.max_keyframes);
    let mut keys: Vec<TrackKey<Path>> = Vec::with_capacity(times.len());
    for t in times {
        let p = eval(t as f64);
        ctx.count_vertices(path_vertex_count(&p))?;
        keys.push(TrackKey::new(t, p));
    }
    Ok(Track::try_from_keys(keys).unwrap_or_else(|| Track::constant(eval(0.0))))
}

fn sample_ellipse_to_path(
    center: &Track<[f32; 2]>,
    radius: &Track<[f32; 2]>,
    ctx: &mut LowerCtx<'_>,
) -> Result<Track<Path>, LottieError> {
    let eval = |t: f64| ellipse_path(center.sample(t), radius.sample(t));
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
    crate::sort::small_sort_unstable_by(&mut times, |a, b| a.total_cmp(b).is_lt());
    times.dedup_by(|a, b| (*a - *b).abs() <= 1e-4);
    times.truncate(ctx.limits.max_keyframes);
    let mut keys: Vec<TrackKey<Path>> = Vec::with_capacity(times.len());
    for t in times {
        let p = eval(t as f64);
        ctx.count_vertices(path_vertex_count(&p))?;
        keys.push(TrackKey::new(t, p));
    }
    Ok(Track::try_from_keys(keys).unwrap_or_else(|| Track::constant(eval(0.0))))
}

fn transform_path_track(
    path: &Track<Path>,
    xform: &Track<Transform2D>,
    ctx: &mut LowerCtx<'_>,
) -> Result<Track<Path>, LottieError> {
    if path.is_constant() && xform.is_constant() {
        return Ok(Track::constant(transform_path(
            &path.sample(0.0),
            xform.sample(0.0).to_affine(),
        )));
    }
    let mut times: Vec<f32> = path
        .iter_keys()
        .map(|k| k.time)
        .chain(xform.iter_keys().map(|k| k.time))
        .collect();
    if times.is_empty() {
        times.push(0.0);
    }
    crate::sort::small_sort_unstable_by(&mut times, |a, b| a.total_cmp(b).is_lt());
    times.dedup_by(|a, b| (*a - *b).abs() <= 1e-4);
    times.truncate(ctx.limits.max_keyframes);
    let extra_keys = times.len().saturating_sub(path.key_count() + xform.key_count());
    if extra_keys > 0 {
        ctx.count_keyframes(extra_keys)?;
    }
    let mut keys: Vec<TrackKey<Path>> = Vec::with_capacity(times.len());
    for (idx, t) in times.into_iter().enumerate() {
        let p = path.sample(t as f64);
        if idx > 0 {
            ctx.count_vertices(path_vertex_count(&p))?;
        }
        let m = xform.sample(t as f64).to_affine();
        keys.push(TrackKey::new(t, transform_path(&p, m)));
    }
    Ok(Track::try_from_keys(keys).unwrap_or_else(|| {
        Track::constant(transform_path(&path.sample(0.0), xform.sample(0.0).to_affine()))
    }))
}
