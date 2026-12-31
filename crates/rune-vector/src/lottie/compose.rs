//! Gradient stop decoding, multi-channel track composition, and decomposed `Transform2D`
//! lowering for Bodymovin / Lottie properties.

use std::f32::consts::PI;

use rune_json::Value;

use rune_core::color::{Color, srgb_decode};
use rune_shape::Gradient as ShapeGradient;

use super::anim::{
    EPS_T, LowerCtx, TimeMap, check_expression, is_animated_prop, parse_keyframe_easing,
    parse_scalar_track, parse_vec2_track,
};
use super::limits::{LottieError, LottieWarningKind};
use super::lower::masks::{merge_segment_easings, segment_easing_at};
use super::parse::{JsonObj, field_f64, field_i64, field_obj, obj_get, val_f32};
use super::super::track::{Track, TrackEasing, TrackKey, VectorLerp};
use super::super::transform::Transform2D;

const MERGE_CURVE_SUBDIVS: usize = 64;
const MAX_GRADIENT_STOPS: usize = 64;

#[inline]
fn stop_heap_units(stop_count: usize) -> usize {
    if stop_count > 2 { stop_count.div_ceil(4) } else { 0 }
}

/// Keyframe-equivalent budget weight for heap-allocated colour stops (`> 2` stops per ramp)
/// owned by a [`Track<ShapeGradient>`].
pub(super) fn gradient_heap_stop_units(track: &Track<ShapeGradient>) -> usize {
    if let Some(g) = track.as_constant() {
        return stop_heap_units(g.stops().len());
    }
    track
        .iter_keys()
        .map(|k| stop_heap_units(k.value.stops().len()))
        .fold(0usize, usize::saturating_add)
}

fn decode_gradient_stops(
    raw_vals: &[Value],
    color_count: usize,
    ctx: &mut LowerCtx<'_>,
) -> Result<Vec<(f32, Color)>, LottieError> {
    ctx.count_walk_steps(raw_vals.len())?;
    let max_colors_cap = color_count.min(MAX_GRADIENT_STOPS);
    if max_colors_cap == 0 || raw_vals.len() < 4 {
        return Ok(Vec::new());
    }
    let mut nums = raw_vals.iter().filter_map(val_f32);
    let mut stops = Vec::new();
    for _ in 0..max_colors_cap {
        let (Some(pos), Some(r), Some(g), Some(b)) =
            (nums.next(), nums.next(), nums.next(), nums.next())
        else {
            break;
        };
        if stops.is_empty() {
            stops.reserve_exact(max_colors_cap.min(raw_vals.len() / 4));
        }
        stops.push((
            pos.clamp(0.0, 1.0),
            Color {
                r: srgb_decode(r.clamp(0.0, 1.0)),
                g: srgb_decode(g.clamp(0.0, 1.0)),
                b: srgb_decode(b.clamp(0.0, 1.0)),
                a: 1.0,
            },
        ));
    }
    if stops.len() < max_colors_cap {
        return Ok(stops);
    }
    let skip = (color_count - stops.len()).saturating_mul(4);
    if skip > raw_vals.len() || (skip > 0 && nums.nth(skip - 1).is_none()) {
        return Ok(stops);
    }
    let mut alpha_buf = [(0.0f32, 0.0f32); MAX_GRADIENT_STOPS];
    let mut alpha_len = 0usize;
    while alpha_len < MAX_GRADIENT_STOPS {
        let (Some(pos), Some(alpha)) = (nums.next(), nums.next()) else {
            break;
        };
        alpha_buf[alpha_len] = (pos.clamp(0.0, 1.0), alpha.clamp(0.0, 1.0));
        alpha_len += 1;
    }
    let alpha_stops = &alpha_buf[..alpha_len];
    if !alpha_stops.is_empty() {
        let last = alpha_stops[alpha_stops.len() - 1];
        for (p, color) in &mut stops {
            let t = *p;
            color.a = if t <= alpha_stops[0].0 {
                alpha_stops[0].1
            } else if t >= last.0 {
                last.1
            } else {
                let mut sampled = last.1;
                for w in alpha_stops.windows(2) {
                    if t <= w[1].0 {
                        let span = w[1].0 - w[0].0;
                        let u = if span > 1e-6 { ((t - w[0].0) / span).clamp(0.0, 1.0) } else { 1.0 };
                        sampled = w[0].1 + (w[1].1 - w[0].1) * u;
                        break;
                    }
                }
                sampled
            };
        }
    }
    Ok(stops)
}

fn build_shape_gradient(
    is_radial: bool,
    start: [f32; 2],
    end: [f32; 2],
    stops: &[(f32, Color)],
) -> ShapeGradient {
    if is_radial {
        let radius = ((end[0] - start[0]).hypot(end[1] - start[1])).max(1e-4);
        ShapeGradient::radial(start, radius, stops)
    } else {
        ShapeGradient::linear(start, end, stops)
    }
}

/// Decodes a Bodymovin gradient fill (`gf`) or gradient stroke (`gs`) object into
/// `Track<ShapeGradient>`.
pub(super) fn parse_gradient_track(
    item: &JsonObj,
    time: TimeMap,
    ctx: &mut LowerCtx<'_>,
) -> Result<Track<ShapeGradient>, LottieError> {
    let is_radial = field_i64(item, "t").unwrap_or(1) == 2;
    let start_track = parse_vec2_track(obj_get(item, "s"), [0.0, 0.0], 1.0, time, ctx)?;
    let end_track = parse_vec2_track(obj_get(item, "e"), [100.0, 0.0], 1.0, time, ctx)?;

    let Some(g_obj) = field_obj(item, "g") else {
        return Ok(Track::constant(ShapeGradient::linear([0.0, 0.0], [1.0, 0.0], [])));
    };
    let color_count = field_i64(g_obj, "p").unwrap_or(0).max(0) as usize;
    let Some(k_prop) = field_obj(g_obj, "k") else {
        return Ok(Track::constant(ShapeGradient::linear([0.0, 0.0], [1.0, 0.0], [])));
    };
    check_expression(k_prop, ctx);
    let Some(k_val) = obj_get(k_prop, "k") else {
        return Ok(Track::constant(ShapeGradient::linear([0.0, 0.0], [1.0, 0.0], [])));
    };

    let mut animated_stops = false;
    let stops_keyframes: Vec<(f64, Vec<(f32, Color)>, TrackEasing)> = if !is_animated_prop(k_prop) {
        let stops = match k_val.as_array() {
            Some(a) => decode_gradient_stops(a, color_count, ctx)?,
            None => Vec::new(),
        };
        vec![(0.0, stops, TrackEasing::Linear)]
    } else {
        let Some(arr) = k_val.as_array() else {
            return Ok(Track::constant(ShapeGradient::linear([0.0, 0.0], [1.0, 0.0], [])));
        };
        if arr.len() > ctx.limits.max_keyframes {
            return Err(LottieError::KeyframeLimitExceeded { max: ctx.limits.max_keyframes });
        }
        ctx.count_keyframes(arr.len())?;
        animated_stops = true;
        let mut list = Vec::with_capacity(arr.len());
        for (idx, entry) in arr.iter().enumerate() {
            let Some(kf) = entry.as_object() else { continue };
            let Some(frame) = field_f64(kf, "t") else { continue };
            let raw_arr = obj_get(kf, "s").and_then(Value::as_array).or_else(|| {
                idx.checked_sub(1)
                    .and_then(|p| arr.get(p))
                    .and_then(Value::as_object)
                    .and_then(|p| obj_get(p, "e"))
                    .and_then(Value::as_array)
            });
            let stops = match raw_arr {
                Some(a) => decode_gradient_stops(a, color_count, ctx)?,
                None => Vec::new(),
            };
            list.push((time.frame_to_raw_secs(frame), stops, parse_keyframe_easing(kf)));
        }
        list
    };

    if stops_keyframes.len() <= 1 && start_track.is_constant() && end_track.is_constant() {
        let stops = stops_keyframes.first().map_or(&[][..], |(_, s, _)| s.as_slice());
        let stop_units = stop_heap_units(stops.len());
        if stop_units > 0 {
            ctx.count_keyframes(stop_units)?;
        }
        return Ok(Track::constant(build_shape_gradient(
            is_radial,
            start_track.sample(0.0),
            end_track.sample(0.0),
            stops,
        )));
    }

    // Collect unified timeline timestamps across start, end, and stop keyframes.
    let mut times: Vec<f64> = Vec::with_capacity(
        (start_track.key_count() + end_track.key_count() + stops_keyframes.len()).max(1),
    );
    times.extend(start_track.iter_keys().map(|k| k.time as f64));
    times.extend(end_track.iter_keys().map(|k| k.time as f64));
    for &(t, _, _) in &stops_keyframes {
        if t >= 0.0 {
            times.push(t);
        }
    }
    if times.is_empty() {
        times.push(0.0);
    }
    let grad_non_linear = start_track.iter_keys().any(|k| !matches!(k.easing, TrackEasing::Linear))
        || end_track.iter_keys().any(|k| !matches!(k.easing, TrackEasing::Linear))
        || stops_keyframes.iter().any(|&(_, _, e)| !matches!(e, TrackEasing::Linear));
    let sample_times: Vec<f64> = if grad_non_linear {
        build_merged_schedule(times, ctx.limits.max_keyframes, ctx, |_, _| None)
            .into_iter()
            .map(|(t, _)| t)
            .collect()
    } else {
        dedup_times(times)
    };
    let base_keys = start_track.key_count()
        + end_track.key_count()
        + if animated_stops { stops_keyframes.len() } else { 0 };
    let extra_keys = sample_times.len().saturating_sub(base_keys);
    if extra_keys > 0 {
        ctx.count_keyframes(extra_keys)?;
    }
    let max_stops = stops_keyframes.iter().map(|(_, s, _)| s.len()).max().unwrap_or(0);
    let stop_units = sample_times
        .len()
        .checked_mul(stop_heap_units(max_stops))
        .ok_or(LottieError::KeyframeLimitExceeded { max: ctx.limits.max_total_keyframes })?;
    if stop_units > 0 {
        ctx.count_keyframes(stop_units)?;
    }

    let sample_stops_at = |t: f64| -> Vec<(f32, Color)> {
        if stops_keyframes.is_empty() {
            return Vec::new();
        }
        if stops_keyframes.len() == 1 || t <= stops_keyframes[0].0 + EPS_T {
            return stops_keyframes[0].1.clone();
        }
        let last = &stops_keyframes[stops_keyframes.len() - 1];
        if t >= last.0 - EPS_T {
            return last.1.clone();
        }
        let mut seg = 0usize;
        while seg + 1 < stops_keyframes.len() && stops_keyframes[seg + 1].0 <= t + EPS_T {
            seg += 1;
        }
        let (t0, ref s0, easing) = stops_keyframes[seg];
        let Some((t1, s1, _)) = stops_keyframes.get(seg + 1) else {
            return s0.clone();
        };
        let span = *t1 - t0;
        if span <= EPS_T {
            return s1.clone();
        }
        let u = ((t - t0) / span).clamp(0.0, 1.0);
        let eased = easing.eval(u, span);
        let g0 = build_shape_gradient(is_radial, [0.0, 0.0], [1.0, 0.0], s0);
        let g1 = build_shape_gradient(is_radial, [0.0, 0.0], [1.0, 0.0], s1);
        g0.lerp(&g1, eased).stops().to_vec()
    };

    let keys: Vec<TrackKey<ShapeGradient>> = sample_times
        .into_iter()
        .map(|t| {
            let s = start_track.sample(t);
            let e = end_track.sample(t);
            let stops = sample_stops_at(t);
            TrackKey::new(t as f32, build_shape_gradient(is_radial, s, e, &stops))
        })
        .collect();
    Ok(Track::try_from_keys(keys)
        .unwrap_or_else(|| Track::constant(ShapeGradient::linear([0.0, 0.0], [1.0, 0.0], []))))
}

fn collect_track_times<T>(track: &Track<T>, out: &mut Vec<f64>, has_non_linear: &mut bool) {
    for k in track.iter_keys() {
        out.push(k.time as f64);
        if !matches!(k.easing, TrackEasing::Linear) {
            *has_non_linear = true;
        }
    }
}

fn dedup_times(mut times: Vec<f64>) -> Vec<f64> {
    rune_core::sort::small_sort_unstable_by(&mut times, |a, b| a.total_cmp(b).is_lt());
    let mut unique: Vec<f64> = Vec::with_capacity(times.len());
    for t in times {
        let t = t.max(0.0);
        if unique.last().is_none_or(|&prev| (t - prev).abs() > 1e-4) {
            unique.push(t);
        }
    }
    unique
}

/// Builds a merged `(time, outgoing_easing)` schedule across `times`.
///
/// Intervals where `interval_easing(t0, t1)` returns `Some(e)` keep their exact easing with zero
/// extra keyframes. Intervals returning `None` share the remaining `max_keys` budget evenly up to
/// `MERGE_CURVE_SUBDIVS` steps each, recording [`LottieWarningKind::EasingSubdivisionCapped`] when
/// `max_keys` truncates the subdivision density.
fn build_merged_schedule(
    times: Vec<f64>,
    max_keys: usize,
    ctx: &mut LowerCtx<'_>,
    interval_easing: impl Fn(f64, f64) -> Option<TrackEasing>,
) -> Vec<(f64, TrackEasing)> {
    let unique = dedup_times(times);
    if unique.len() <= 1 {
        return unique.into_iter().map(|t| (t, TrackEasing::Linear)).collect();
    }
    let easings: Vec<Option<TrackEasing>> = unique
        .windows(2)
        .map(|w| if w[1] - w[0] <= 1e-4 { Some(TrackEasing::Linear) } else { interval_easing(w[0], w[1]) })
        .collect();
    let n_curved = easings.iter().filter(|e| e.is_none()).count();
    let budget = max_keys.saturating_sub(unique.len());
    let subdivs = match budget.checked_div(n_curved) {
        None => 1,
        Some(per) => {
            let desired_extra = MERGE_CURVE_SUBDIVS - 1;
            let extra_per = per.min(desired_extra);
            if extra_per < desired_extra {
                ctx.warn(
                    LottieWarningKind::EasingSubdivisionCapped,
                    "merged multi-channel easing subdivision was capped by max_keyframes",
                );
            }
            extra_per + 1
        }
    };
    let mut out = Vec::with_capacity(unique.len() + n_curved * (subdivs - 1));
    for (w, &ease) in unique.windows(2).zip(&easings) {
        let (t0, t1) = (w[0], w[1]);
        if let Some(e) = ease {
            out.push((t0, e));
        } else {
            out.push((t0, TrackEasing::Linear));
            let span = t1 - t0;
            for s in 1..subdivs {
                out.push((t0 + span * (s as f64 / subdivs as f64), TrackEasing::Linear));
            }
        }
    }
    if let Some(&last) = unique.last() {
        out.push((last, TrackEasing::Linear));
    }
    out
}

#[inline]
fn hold_jumps<T: VectorLerp + PartialEq>(
    track: &Track<T>,
    ease: Option<TrackEasing>,
    t0: f64,
    t1: f64,
) -> bool {
    matches!(ease, Some(TrackEasing::Hold)) && !track.is_constant() && track.sample(t0) != track.sample(t1)
}

/// Combines two independent `Track<f32>` channels into one `Track<[f32; 2]>`.
pub(super) fn combine_pair_tracks(
    tx: &Track<f32>,
    ty: &Track<f32>,
    ctx: &mut LowerCtx<'_>,
) -> Result<Track<[f32; 2]>, LottieError> {
    if tx.is_constant() && ty.is_constant() {
        return Ok(Track::constant([tx.sample(0.0), ty.sample(0.0)]));
    }
    if tx.is_constant() {
        let x = tx.sample(0.0);
        let keys: Vec<TrackKey<[f32; 2]>> = ty
            .iter_keys()
            .map(|k| TrackKey::with_easing(k.time, [x, k.value], k.easing))
            .collect();
        return Ok(Track::try_from_keys(keys)
            .unwrap_or_else(|| Track::constant([x, ty.sample(0.0)])));
    }
    if ty.is_constant() {
        let y = ty.sample(0.0);
        let keys: Vec<TrackKey<[f32; 2]>> = tx
            .iter_keys()
            .map(|k| TrackKey::with_easing(k.time, [k.value, y], k.easing))
            .collect();
        return Ok(Track::try_from_keys(keys)
            .unwrap_or_else(|| Track::constant([tx.sample(0.0), y])));
    }
    // `collect_track_times` pushes one time per key.
    let mut times = Vec::with_capacity(tx.key_count() + ty.key_count());
    let mut non_linear = false;
    collect_track_times(tx, &mut times, &mut non_linear);
    collect_track_times(ty, &mut times, &mut non_linear);
    let schedule = if non_linear {
        build_merged_schedule(times, ctx.limits.max_keyframes, ctx, |t0, t1| {
            let ex = segment_easing_at(tx, t0, t1);
            let ey = segment_easing_at(ty, t0, t1);
            let e = merge_segment_easings([ex, ey])?;
            if !matches!(e, TrackEasing::Hold)
                && (hold_jumps(tx, ex, t0, t1) || hold_jumps(ty, ey, t0, t1))
            {
                return None;
            }
            Some(e)
        })
    } else {
        dedup_times(times).into_iter().map(|t| (t, TrackEasing::Linear)).collect()
    };
    let extra_keys = schedule.len().saturating_sub(tx.key_count() + ty.key_count());
    if extra_keys > 0 {
        ctx.count_keyframes(extra_keys)?;
    }
    let keys: Vec<TrackKey<[f32; 2]>> = schedule
        .into_iter()
        .map(|(t, e)| TrackKey::with_easing(t as f32, [tx.sample(t), ty.sample(t)], e))
        .collect();
    Ok(Track::try_from_keys(keys)
        .unwrap_or_else(|| Track::constant([tx.sample(0.0), ty.sample(0.0)])))
}

fn compose_transform_sample(
    anchor: [f32; 2],
    position: [f32; 2],
    scale: [f32; 2],
    rotate: f32,
    skew: f32,
    skew_axis: f32,
) -> Transform2D {
    let (sa_s, sa_c) = skew_axis.sin_cos();
    let sk = if skew.abs() > 1e-5 { [-skew * sa_c, -skew * sa_s] } else { [0.0, 0.0] };
    Transform2D {
        translate: [position[0] - anchor[0], position[1] - anchor[1]],
        scale,
        rotate,
        skew: sk,
        pivot: anchor,
    }
}

/// Decodes a Bodymovin transform object (`ks` on a layer or `tr` in a shape group) into
/// `(Track<Transform2D>, Track<f32> opacity)`.
pub(super) fn parse_transform(
    ks_val: Option<&Value>,
    time: TimeMap,
    ctx: &mut LowerCtx<'_>,
) -> Result<(Track<Transform2D>, Track<f32>), LottieError> {
    let Some(ks) = ks_val.and_then(Value::as_object) else {
        return Ok((Track::constant(Transform2D::IDENTITY), Track::constant(1.0)));
    };
    let deg_to_rad = PI / 180.0;
    let anchor = parse_vec2_track(obj_get(ks, "a"), [0.0, 0.0], 1.0, time, ctx)?;
    let position = parse_vec2_track(obj_get(ks, "p"), [0.0, 0.0], 1.0, time, ctx)?;
    let scale = parse_vec2_track(obj_get(ks, "s"), [100.0, 100.0], 0.01, time, ctx)?;
    let rot_prop = obj_get(ks, "r").or_else(|| obj_get(ks, "rz"));
    let rotate = parse_scalar_track(rot_prop, 0.0, deg_to_rad, time, ctx)?;
    let skew = parse_scalar_track(obj_get(ks, "sk"), 0.0, deg_to_rad, time, ctx)?;
    let skew_axis = parse_scalar_track(obj_get(ks, "sa"), 0.0, deg_to_rad, time, ctx)?;
    let opacity = parse_scalar_track(obj_get(ks, "o"), 100.0, 0.01, time, ctx)?;

    let a_c = anchor.is_constant();
    let p_c = position.is_constant();
    let s_c = scale.is_constant();
    let r_c = rotate.is_constant();
    let sk_c = skew.is_constant();
    let sa_c = skew_axis.is_constant();

    let eval_at = |t: f64| {
        compose_transform_sample(
            anchor.sample(t),
            position.sample(t),
            scale.sample(t),
            rotate.sample(t),
            skew.sample(t),
            skew_axis.sample(t),
        )
    };

    if a_c && p_c && s_c && r_c && sk_c && sa_c {
        return Ok((Track::constant(eval_at(0.0)), opacity));
    }

    // Fast path: when exactly one transform channel animates, preserve its exact keyframes & easings.
    let animated_count = (!a_c as u8)
        + (!p_c as u8)
        + (!s_c as u8)
        + (!r_c as u8)
        + (!sk_c as u8)
        + (!sa_c as u8);
    if animated_count == 1 {
        let a0 = anchor.sample(0.0);
        let p0 = position.sample(0.0);
        let s0 = scale.sample(0.0);
        let r0 = rotate.sample(0.0);
        let sk0 = skew.sample(0.0);
        let sa0 = skew_axis.sample(0.0);
        let keys: Vec<TrackKey<Transform2D>> = if !a_c {
            anchor
                .iter_keys()
                .map(|k| TrackKey::with_easing(k.time, compose_transform_sample(k.value, p0, s0, r0, sk0, sa0), k.easing))
                .collect()
        } else if !p_c {
            position
                .iter_keys()
                .map(|k| TrackKey::with_easing(k.time, compose_transform_sample(a0, k.value, s0, r0, sk0, sa0), k.easing))
                .collect()
        } else if !s_c {
            scale
                .iter_keys()
                .map(|k| TrackKey::with_easing(k.time, compose_transform_sample(a0, p0, k.value, r0, sk0, sa0), k.easing))
                .collect()
        } else if !r_c {
            rotate
                .iter_keys()
                .map(|k| TrackKey::with_easing(k.time, compose_transform_sample(a0, p0, s0, k.value, sk0, sa0), k.easing))
                .collect()
        } else if !sk_c {
            skew
                .iter_keys()
                .map(|k| TrackKey::with_easing(k.time, compose_transform_sample(a0, p0, s0, r0, k.value, sa0), k.easing))
                .collect()
        } else {
            skew_axis
                .iter_keys()
                .map(|k| TrackKey::with_easing(k.time, compose_transform_sample(a0, p0, s0, r0, sk0, k.value), k.easing))
                .collect()
        };
        let track = Track::try_from_keys(keys).unwrap_or_else(|| Track::constant(eval_at(0.0)));
        return Ok((track, opacity));
    }

    let keys = [anchor.key_count(), position.key_count(), scale.key_count(), rotate.key_count(), skew.key_count(), skew_axis.key_count()];
    let mut times = Vec::with_capacity(keys.iter().sum());
    let mut non_linear = false;
    collect_track_times(&anchor, &mut times, &mut non_linear);
    collect_track_times(&position, &mut times, &mut non_linear);
    collect_track_times(&scale, &mut times, &mut non_linear);
    collect_track_times(&rotate, &mut times, &mut non_linear);
    collect_track_times(&skew, &mut times, &mut non_linear);
    collect_track_times(&skew_axis, &mut times, &mut non_linear);

    let schedule = if non_linear || (!sa_c && (!sk_c || skew.sample(0.0).abs() > 1e-5)) {
        build_merged_schedule(times, ctx.limits.max_keyframes, ctx, |t0, t1| {
            let ea = segment_easing_at(&anchor, t0, t1);
            let ep = segment_easing_at(&position, t0, t1);
            let es = segment_easing_at(&scale, t0, t1);
            let er = segment_easing_at(&rotate, t0, t1);
            let esk = segment_easing_at(&skew, t0, t1);
            let esa = segment_easing_at(&skew_axis, t0, t1);
            if !matches!(esa, Some(TrackEasing::Hold))
                && (skew.sample(t0).abs() > 1e-5
                    || skew.sample(t1).abs() > 1e-5
                    || !matches!(esk, Some(TrackEasing::Hold)))
            {
                return None;
            }
            let e = merge_segment_easings([ea, ep, es, er, esk, esa])?;
            if !matches!(e, TrackEasing::Hold)
                && (hold_jumps(&anchor, ea, t0, t1)
                    || hold_jumps(&position, ep, t0, t1)
                    || hold_jumps(&scale, es, t0, t1)
                    || hold_jumps(&rotate, er, t0, t1)
                    || hold_jumps(&skew, esk, t0, t1)
                    || hold_jumps(&skew_axis, esa, t0, t1))
            {
                return None;
            }
            Some(e)
        })
    } else {
        dedup_times(times).into_iter().map(|t| (t, TrackEasing::Linear)).collect()
    };
    let input_keys = anchor.key_count()
        + position.key_count()
        + scale.key_count()
        + rotate.key_count()
        + skew.key_count()
        + skew_axis.key_count();
    let extra_keys = schedule.len().saturating_sub(input_keys);
    if extra_keys > 0 {
        ctx.count_keyframes(extra_keys)?;
    }
    let keys: Vec<TrackKey<Transform2D>> = schedule
        .into_iter()
        .map(|(t, e)| TrackKey::with_easing(t as f32, eval_at(t), e))
        .collect();
    let track = Track::try_from_keys(keys).unwrap_or_else(|| Track::constant(eval_at(0.0)));
    Ok((track, opacity))
}
