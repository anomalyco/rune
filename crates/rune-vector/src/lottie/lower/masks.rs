//! Lower Bodymovin layer mask stacks (`masksProperties`) and path-track combination helpers.

use rune_shape::Path;

use crate::lottie::anim::{LowerCtx, TimeMap, parse_path_track, parse_scalar_track, path_vertex_count};
use crate::lottie::limits::{LottieError, LottieWarningKind};
use crate::lottie::parse::{JsonObj, field_array, field_bool, field_str, obj_get};
use crate::scene::ext::{
    MaskItem, MaskMode, ellipse_path_scaled, orient_lottie_rect_points, rounded_rect_points_scaled,
};
use crate::track::eval::split_easing_subrange;
use crate::{Track, TrackEasing, TrackKey, Transform2D, transform_path};

const KEY_TIME_EPS: f64 = 1e-4;

/// Caps a sorted timestamp list to at most `max` entries while preserving both the first and last
/// timestamp (evenly subsampling interior keys instead of dropping the tail of the animation).
pub(in crate::lottie) fn cap_times_preserving_span(times: &mut Vec<f32>, max: usize) {
    if times.len() <= max {
        return;
    }
    if max <= 1 {
        times.truncate(max);
        return;
    }
    let last_idx = times.len() - 1;
    let mut kept = Vec::with_capacity(max);
    for i in 0..max {
        let src = (i * last_idx) / (max - 1);
        kept.push(times[src]);
    }
    *times = kept;
}

/// Classifies how `track` behaves on the half-open interval `[t0, t1)` (`t1 > t0`), splitting
/// partial cubic-Bézier spans via de Casteljau so interior keys do not discard easing.
pub(in crate::lottie) fn segment_easing_at<T: PartialEq>(
    track: &Track<T>,
    t0: f64,
    t1: f64,
) -> Option<TrackEasing> {
    if track.is_constant() {
        return Some(TrackEasing::Hold);
    }
    if track.is_eval() {
        return None;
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
    let (pt, nt) = (prev.time as f64, next.time as f64);
    if (pt - t0).abs() <= KEY_TIME_EPS && (nt - t1).abs() <= KEY_TIME_EPS {
        Some(prev.easing)
    } else if nt > pt + KEY_TIME_EPS {
        let u0 = ((t0 - pt) / (nt - pt)).clamp(0.0, 1.0);
        let u1 = ((t1 - pt) / (nt - pt)).clamp(0.0, 1.0);
        split_easing_subrange(prev.easing, u0, u1)
    } else {
        None
    }
}

/// Combines per-channel `segment_easing_at` results across one interval `[t0, t1)`.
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

/// Extracts the full `masksProperties` stack of a layer (add, subtract, intersect, inverted,
/// opacity `o`, and expansion `x`; `l`/`d`/`f` map to additive like lottie-web's SVG renderer).
pub(super) fn extract_layer_masks(
    layer: &JsonObj,
    time: TimeMap,
    ctx: &mut LowerCtx<'_>,
) -> Result<Vec<MaskItem>, LottieError> {
    let Some(masks) = field_array(layer, "masksProperties") else {
        return Ok(Vec::new());
    };
    ctx.count_walk_steps(masks.len())?;
    let mut out = Vec::with_capacity(masks.len());
    for mv in masks {
        let Some(m) = mv.as_object() else { continue };
        let mode_str = field_str(m, "mode").unwrap_or("a");
        let mode = match mode_str {
            "n" => continue,
            "a" | "l" | "d" | "f" => MaskMode::Add,
            "s" => MaskMode::Subtract,
            "i" => MaskMode::Intersect,
            _ => {
                ctx.warn(LottieWarningKind::UnsupportedMaskMode, "unknown mask mode treated as additive");
                MaskMode::Add
            }
        };
        let inverted = field_bool(m, "inv");
        let path = parse_path_track(obj_get(m, "pt"), false, time, ctx)?;
        let opacity = parse_scalar_track(obj_get(m, "o"), 100.0, 0.01, time, ctx)?;
        let expansion = parse_scalar_track(obj_get(m, "x"), 0.0, 1.0, time, ctx)?;
        out.push(MaskItem { mode, inverted, path, opacity, expansion });
    }
    Ok(out)
}

#[inline]
pub(in crate::lottie) fn reverse_path_winding(path: &mut Path) {
    for sub in &mut path.subpaths {
        sub.points.reverse();
    }
}

/// Concatenates multiple `Track<Path>` outlines into a single compound `Track<Path>`, preserving
/// hold keyframes and shared/split segment easings.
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
    let mut times: Vec<f32> = Vec::new();
    for tr in &tracks {
        tr.collect_key_times(&mut times);
    }
    if times.is_empty() {
        times.push(0.0);
    }
    rune_core::sort::small_sort_unstable_by(&mut times, |a, b| a.total_cmp(b).is_lt());
    times.dedup_by(|a, b| (*a - *b).abs() <= 1e-4);
    cap_times_preserving_span(&mut times, ctx.limits.max_keyframes);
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
    let sc = ctx.flatten_scale;
    let eval = |t: f64| {
        let c = center.sample(t);
        let s = size.sample(t);
        let r = radius.sample(t).max(0.0);
        let rect = [c[0] - s[0] * 0.5, c[1] - s[1] * 0.5, s[0], s[1]];
        let mut pts = rounded_rect_points_scaled(rect, [r; 4], sc);
        orient_lottie_rect_points(&mut pts, rect, r, reverse);
        if pts.len() >= 3 {
            Path { subpaths: vec![rune_shape::Subpath { points: pts, closed: true }] }
        } else {
            Path::new()
        }
    };
    if center.is_constant() && size.is_constant() && radius.is_constant() {
        let p = eval(0.0);
        ctx.count_vertices(path_vertex_count(&p))?;
        return Ok(Track::constant(p));
    }
    let mut times = Vec::new();
    center.collect_key_times(&mut times);
    size.collect_key_times(&mut times);
    radius.collect_key_times(&mut times);
    if times.is_empty() {
        times.push(0.0);
    }
    rune_core::sort::small_sort_unstable_by(&mut times, |a, b| a.total_cmp(b).is_lt());
    times.dedup_by(|a, b| (*a - *b).abs() <= 1e-4);
    cap_times_preserving_span(&mut times, ctx.limits.max_keyframes);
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
    let sc = ctx.flatten_scale;
    let eval = |t: f64| {
        let mut p = ellipse_path_scaled(center.sample(t), radius.sample(t), sc);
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
    let mut times = Vec::new();
    center.collect_key_times(&mut times);
    radius.collect_key_times(&mut times);
    if times.is_empty() {
        times.push(0.0);
    }
    rune_core::sort::small_sort_unstable_by(&mut times, |a, b| a.total_cmp(b).is_lt());
    times.dedup_by(|a, b| (*a - *b).abs() <= 1e-4);
    cap_times_preserving_span(&mut times, ctx.limits.max_keyframes);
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
        if !path.is_eval() {
            let keys: Vec<TrackKey<Path>> = path
                .iter_keys()
                .map(|k| TrackKey::with_easing(k.time, transform_path(&k.value, m), k.easing))
                .collect();
            return Ok(Track::try_from_keys(keys)
                .unwrap_or_else(|| Track::constant(transform_path(&path.sample(0.0), m))));
        }
    }
    if path.is_constant() && !xform.is_eval() {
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
    let mut times = Vec::new();
    path.collect_key_times(&mut times);
    xform.collect_key_times(&mut times);
    if times.is_empty() {
        times.push(0.0);
    }
    rune_core::sort::small_sort_unstable_by(&mut times, |a, b| a.total_cmp(b).is_lt());
    times.dedup_by(|a, b| (*a - *b).abs() <= 1e-4);
    cap_times_preserving_span(&mut times, ctx.limits.max_keyframes);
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
                    keys.push(TrackKey::with_easing(next_t, transform_path(&p1, m0), TrackEasing::Hold));
                }
            }
        }
    }
    Ok(Track::try_from_keys(keys).unwrap_or_else(|| {
        Track::constant(transform_path(&path.sample(0.0), xform.sample(0.0).to_affine()))
    }))
}