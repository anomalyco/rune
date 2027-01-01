//! Gradient stop decoding (with merged opacity stops and radial highlight focal points),
//! multi-channel track scheduling, and exact 2D/3D Lottie transform lowering.

use std::f32::consts::PI;

use rune_core::color::{Color, srgb_decode};
use rune_json::Value;
use rune_shape::Gradient as ShapeGradient;

use super::super::scene::ext::LottieTransform;
use super::super::track::eval::{ComposedTransform2D, composed_transform_track, lerp_color_srgb};
use super::super::track::{Track, TrackEasing, TrackKey};
use super::super::transform::Transform2D;
use super::anim::{
    EPS_T, LowerCtx, TimeMap, check_expression, is_animated_prop, parse_keyframe_easing,
    parse_scalar_track, parse_vec_axis_track, parse_vec2_track, parse_vec2_with_spatial,
};
use super::limits::{LottieError, LottieWarningKind};
use super::parse::{JsonObj, field_f64, field_i64, field_obj, obj_get, val_f32};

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

fn sample_srgb_rgb(stops: &[(f32, [f32; 3])], t: f32) -> [f32; 3] {
    if t <= stops[0].0 {
        return stops[0].1;
    }
    let last = stops[stops.len() - 1];
    if t >= last.0 {
        return last.1;
    }
    for w in stops.windows(2) {
        if t <= w[1].0 {
            let span = w[1].0 - w[0].0;
            let u = if span > 1e-6 { ((t - w[0].0) / span).clamp(0.0, 1.0) } else { 1.0 };
            return [
                w[0].1[0] + (w[1].1[0] - w[0].1[0]) * u,
                w[0].1[1] + (w[1].1[1] - w[0].1[1]) * u,
                w[0].1[2] + (w[1].1[2] - w[0].1[2]) * u,
            ];
        }
    }
    last.1
}

fn sample_alpha(stops: &[(f32, f32)], t: f32) -> f32 {
    if t <= stops[0].0 {
        return stops[0].1;
    }
    let last = stops[stops.len() - 1];
    if t >= last.0 {
        return last.1;
    }
    for w in stops.windows(2) {
        if t <= w[1].0 {
            let span = w[1].0 - w[0].0;
            let u = if span > 1e-6 { ((t - w[0].0) / span).clamp(0.0, 1.0) } else { 1.0 };
            return w[0].1 + (w[1].1 - w[0].1) * u;
        }
    }
    last.1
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
    let mut color_stops: Vec<(f32, [f32; 3])> = Vec::new();
    for _ in 0..max_colors_cap {
        let (Some(pos), Some(r), Some(g), Some(b)) =
            (nums.next(), nums.next(), nums.next(), nums.next())
        else {
            break;
        };
        if color_stops.is_empty() {
            color_stops.reserve_exact(max_colors_cap.min(raw_vals.len() / 4));
        }
        color_stops.push((
            pos.clamp(0.0, 1.0),
            [r.clamp(0.0, 1.0), g.clamp(0.0, 1.0), b.clamp(0.0, 1.0)],
        ));
    }
    if color_stops.is_empty() {
        return Ok(Vec::new());
    }
    let to_color = |rgb: [f32; 3], a: f32| Color {
        r: srgb_decode(rgb[0]),
        g: srgb_decode(rgb[1]),
        b: srgb_decode(rgb[2]),
        a,
    };
    let mut alpha_buf = [(0.0f32, 0.0f32); MAX_GRADIENT_STOPS];
    let mut alpha_len = 0usize;
    if color_stops.len() == max_colors_cap {
        let skip = (color_count - color_stops.len()).saturating_mul(4);
        if skip <= raw_vals.len() && (skip == 0 || nums.nth(skip - 1).is_some()) {
            while alpha_len < MAX_GRADIENT_STOPS {
                let (Some(pos), Some(alpha)) = (nums.next(), nums.next()) else {
                    break;
                };
                alpha_buf[alpha_len] = (pos.clamp(0.0, 1.0), alpha.clamp(0.0, 1.0));
                alpha_len += 1;
            }
        }
    }
    if alpha_len == 0 {
        return Ok(color_stops.into_iter().map(|(p, rgb)| (p, to_color(rgb, 1.0))).collect());
    }
    let alpha_stops = &mut alpha_buf[..alpha_len];
    rune_core::sort::small_sort_unstable_by(alpha_stops, |a, b| a.0.total_cmp(&b.0).is_lt());
    rune_core::sort::sort_by_u64_key_stable(&mut color_stops, |s| {
        u64::from(rune_core::sort::f32_sort_key(s.0))
    });

    // Merge all colour-stop and opacity-stop positions so intermediate alpha stops are preserved.
    let mut positions: Vec<f32> = Vec::with_capacity(color_stops.len() + alpha_stops.len());
    positions.extend(color_stops.iter().map(|&(p, _)| p));
    positions.extend(alpha_stops.iter().map(|&(p, _)| p));
    rune_core::sort::small_sort_unstable_by(&mut positions, |a, b| a.total_cmp(b).is_lt());
    let mut out = Vec::with_capacity(positions.len().min(MAX_GRADIENT_STOPS));
    for p in positions {
        if out.last().is_some_and(|&(prev, _): &(f32, Color)| (p - prev).abs() <= 1e-4) {
            continue;
        }
        let rgb = sample_srgb_rgb(&color_stops, p);
        let a = sample_alpha(alpha_stops, p);
        out.push((p, to_color(rgb, a)));
        if out.len() >= MAX_GRADIENT_STOPS {
            break;
        }
    }
    Ok(out)
}

fn build_shape_gradient(
    is_radial: bool,
    start: [f32; 2],
    end: [f32; 2],
    highlight_len: f32,
    highlight_angle: f32,
    stops: &[(f32, Color)],
) -> ShapeGradient {
    if is_radial {
        let dx = end[0] - start[0];
        let dy = end[1] - start[1];
        let radius = dx.hypot(dy).max(1e-4);
        let g = ShapeGradient::radial(start, radius, stops);
        if highlight_len.is_finite() && highlight_len.abs() > 1e-4 {
            let h = highlight_len.clamp(-0.99, 0.99);
            let a = if highlight_angle.is_finite() { highlight_angle } else { 0.0 };
            let ang = dy.atan2(dx) + a;
            let focal = [start[0] + ang.cos() * radius * h, start[1] + ang.sin() * radius * h];
            g.with_focal(focal)
        } else {
            g
        }
    } else {
        ShapeGradient::linear(start, end, stops)
    }
}

fn lerp_stops_srgb(s0: &[(f32, Color)], s1: &[(f32, Color)], t: f32) -> Vec<(f32, Color)> {
    if s0.len() == s1.len() {
        return s0
            .iter()
            .zip(s1.iter())
            .map(|(&(p0, c0), &(p1, c1))| ((p0 + (p1 - p0) * t).clamp(0.0, 1.0), lerp_color_srgb(c0, c1, t)))
            .collect();
    }
    let g0 = ShapeGradient::linear([0.0, 0.0], [1.0, 0.0], s0);
    let g1 = ShapeGradient::linear([0.0, 0.0], [1.0, 0.0], s1);
    let mut pos: Vec<f32> = s0.iter().chain(s1.iter()).map(|&(p, _)| p).collect();
    rune_core::sort::small_sort_unstable_by(&mut pos, |a, b| a.total_cmp(b).is_lt());
    pos.dedup_by(|a, b| (*a - *b).abs() <= 1e-4);
    pos.truncate(MAX_GRADIENT_STOPS);
    pos.into_iter().map(|p| (p, lerp_color_srgb(g0.sample(p), g1.sample(p), t))).collect()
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
    let h_track = if is_radial {
        parse_scalar_track(obj_get(item, "h"), 0.0, 0.01, time, ctx)?
    } else {
        Track::constant(0.0)
    };
    let a_track = if is_radial {
        parse_scalar_track(obj_get(item, "a"), 0.0, PI / 180.0, time, ctx)?
    } else {
        Track::constant(0.0)
    };

    let empty = || Track::constant(ShapeGradient::linear([0.0, 0.0], [1.0, 0.0], []));
    let Some(g_obj) = field_obj(item, "g") else { return Ok(empty()) };
    let color_count = field_i64(g_obj, "p").unwrap_or(0).max(0) as usize;
    let Some(k_prop) = field_obj(g_obj, "k") else { return Ok(empty()) };
    check_expression(k_prop, ctx);
    let Some(k_val) = obj_get(k_prop, "k") else { return Ok(empty()) };

    let mut animated_stops = false;
    let stops_keyframes: Vec<(f64, Vec<(f32, Color)>, TrackEasing)> = if !is_animated_prop(k_prop) {
        let stops = match k_val.as_array() {
            Some(a) => decode_gradient_stops(a, color_count, ctx)?,
            None => Vec::new(),
        };
        vec![(0.0, stops, TrackEasing::Linear)]
    } else {
        let Some(arr) = k_val.as_array() else { return Ok(empty()) };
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

    if stops_keyframes.len() <= 1
        && start_track.is_constant()
        && end_track.is_constant()
        && h_track.is_constant()
        && a_track.is_constant()
    {
        let stops = stops_keyframes.first().map_or(&[][..], |(_, s, _)| s.as_slice());
        let stop_units = stop_heap_units(stops.len());
        if stop_units > 0 {
            ctx.count_keyframes(stop_units)?;
        }
        return Ok(Track::constant(build_shape_gradient(
            is_radial,
            start_track.sample(0.0),
            end_track.sample(0.0),
            h_track.sample(0.0),
            a_track.sample(0.0),
            stops,
        )));
    }

    let mut times_f32 = Vec::new();
    start_track.collect_key_times(&mut times_f32);
    end_track.collect_key_times(&mut times_f32);
    h_track.collect_key_times(&mut times_f32);
    a_track.collect_key_times(&mut times_f32);
    let mut times: Vec<f64> = times_f32.into_iter().map(f64::from).collect();
    for &(t, _, _) in &stops_keyframes {
        if t >= 0.0 {
            times.push(t);
        } else {
            times.push(0.0);
        }
    }
    if times.is_empty() {
        times.push(0.0);
    }
    let track_non_linear = |tr: &Track<f32>| {
        tr.is_eval() || tr.iter_keys().any(|k| !matches!(k.easing, TrackEasing::Linear))
    };
    let grad_non_linear = start_track.is_eval()
        || end_track.is_eval()
        || start_track.iter_keys().any(|k| !matches!(k.easing, TrackEasing::Linear))
        || end_track.iter_keys().any(|k| !matches!(k.easing, TrackEasing::Linear))
        || track_non_linear(&h_track)
        || track_non_linear(&a_track)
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
        + h_track.key_count()
        + a_track.key_count()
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
        lerp_stops_srgb(s0, s1, eased)
    };

    let keys: Vec<TrackKey<ShapeGradient>> = sample_times
        .into_iter()
        .map(|t| {
            let stops = sample_stops_at(t);
            TrackKey::new(
                t as f32,
                build_shape_gradient(
                    is_radial,
                    start_track.sample(t),
                    end_track.sample(t),
                    h_track.sample(t),
                    a_track.sample(t),
                    &stops,
                ),
            )
        })
        .collect();
    Ok(Track::try_from_keys(keys).unwrap_or_else(empty))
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

/// Decodes a Bodymovin transform object (`ks` or `tr`) into an exact per-channel
/// [`LottieTransform`] (supporting 3D `rx`/`ry`/`rz`/`or`, 3D spatial depth, `sa` skew axis, and
/// `ao: 1` auto-orient) plus its opacity track.
pub(super) fn parse_lottie_transform(
    ks_val: Option<&Value>,
    is_3d: bool,
    auto_orient: bool,
    time: TimeMap,
    ctx: &mut LowerCtx<'_>,
) -> Result<(LottieTransform, Track<f32>), LottieError> {
    let Some(ks) = ks_val.and_then(Value::as_object) else {
        return Ok((identity_lottie_transform(), Track::constant(1.0)));
    };
    let deg = PI / 180.0;
    let a_prop = obj_get(ks, "a");
    let p_prop = obj_get(ks, "p");
    let s_prop = obj_get(ks, "s");
    let anchor = parse_vec2_track(a_prop, [0.0, 0.0], 1.0, time, ctx)?;
    let (position, position_spatial) = parse_vec2_with_spatial(p_prop, [0.0, 0.0], 1.0, time, ctx)?;
    let scale = parse_vec2_track(s_prop, [100.0, 100.0], 0.01, time, ctx)?;
    let rot_prop = obj_get(ks, "r").or_else(|| obj_get(ks, "rz"));
    let rz = parse_scalar_track(rot_prop, 0.0, deg, time, ctx)?;
    let skew = parse_scalar_track(obj_get(ks, "sk"), 0.0, deg, time, ctx)?;
    let skew_axis = parse_scalar_track(obj_get(ks, "sa"), 0.0, deg, time, ctx)?;
    let opacity = parse_scalar_track(obj_get(ks, "o"), 100.0, 0.01, time, ctx)?;

    let (anchor_z, position_z, scale_z, rx, ry, or_x, or_y, or_z) = if is_3d {
        let or_prop = obj_get(ks, "or");
        (
            parse_vec_axis_track(a_prop, 2, 0.0, 1.0, time, ctx)?,
            parse_vec_axis_track(p_prop, 2, 0.0, 1.0, time, ctx)?,
            parse_vec_axis_track(s_prop, 2, 100.0, 0.01, time, ctx)?,
            parse_scalar_track(obj_get(ks, "rx"), 0.0, deg, time, ctx)?,
            parse_scalar_track(obj_get(ks, "ry"), 0.0, deg, time, ctx)?,
            parse_vec_axis_track(or_prop, 0, 0.0, deg, time, ctx)?,
            parse_vec_axis_track(or_prop, 1, 0.0, deg, time, ctx)?,
            parse_vec_axis_track(or_prop, 2, 0.0, deg, time, ctx)?,
        )
    } else {
        (
            Track::constant(0.0),
            Track::constant(0.0),
            Track::constant(1.0),
            Track::constant(0.0),
            Track::constant(0.0),
            Track::constant(0.0),
            Track::constant(0.0),
            Track::constant(0.0),
        )
    };

    Ok((
        LottieTransform {
            anchor,
            anchor_z,
            position,
            position_z,
            position_spatial,
            scale,
            scale_z,
            rx,
            ry,
            rz,
            or_x,
            or_y,
            or_z,
            skew,
            skew_axis,
            is_3d,
            auto_orient,
        },
        opacity,
    ))
}

pub(super) fn identity_lottie_transform() -> LottieTransform {
    LottieTransform {
        anchor: Track::constant([0.0, 0.0]),
        anchor_z: Track::constant(0.0),
        position: Track::constant([0.0, 0.0]),
        position_z: Track::constant(0.0),
        position_spatial: None,
        scale: Track::constant([1.0, 1.0]),
        scale_z: Track::constant(1.0),
        rx: Track::constant(0.0),
        ry: Track::constant(0.0),
        rz: Track::constant(0.0),
        or_x: Track::constant(0.0),
        or_y: Track::constant(0.0),
        or_z: Track::constant(0.0),
        skew: Track::constant(0.0),
        skew_axis: Track::constant(0.0),
        is_3d: false,
        auto_orient: false,
    }
}

/// Returns `true` when `lt` requires `GroupExt::xform` (3D rotation, auto-orient, or non-zero
/// `skew_axis` with non-zero `skew`) instead of a plain `Track<Transform2D>`.
pub(super) fn needs_exact_lottie_xform(lt: &LottieTransform) -> bool {
    if lt.is_3d || lt.auto_orient {
        return true;
    }
    let has_skew = !lt.skew.is_constant() || lt.skew.sample(0.0).abs() > 1e-5;
    let has_axis = !lt.skew_axis.is_constant() || lt.skew_axis.sample(0.0).abs() > 1e-5;
    has_skew && has_axis
}

/// Converts a 2D `LottieTransform` (with zero `skew_axis`) into an exact `Track<Transform2D>`
/// without subdividing multi-channel eases.
pub(super) fn lottie_transform_to_track(lt: &LottieTransform) -> Track<Transform2D> {
    let sample_at = |t: f64| {
        let a = lt.anchor.sample(t);
        let p = lt.position.sample(t);
        let s = lt.scale.sample(t);
        let r = lt.rz.sample(t);
        let sk = lt.skew.sample(t);
        Transform2D {
            translate: [p[0] - a[0], p[1] - a[1]],
            scale: s,
            rotate: r,
            skew: if sk.abs() > 1e-5 { [-sk, 0.0] } else { [0.0, 0.0] },
            pivot: a,
        }
    };
    if lt.is_constant() {
        return Track::constant(sample_at(0.0));
    }
    composed_transform_track(ComposedTransform2D {
        anchor: lt.anchor.clone(),
        position: lt.position.clone(),
        scale: lt.scale.clone(),
        rotate: lt.rz.clone(),
        skew: lt.skew.clone(),
    })
}

/// Decodes a Bodymovin 2D transform object into `(Track<Transform2D>, Track<f32> opacity)`.
pub(super) fn parse_transform(
    ks_val: Option<&Value>,
    time: TimeMap,
    ctx: &mut LowerCtx<'_>,
) -> Result<(Track<Transform2D>, Track<f32>), LottieError> {
    let (lt, opacity) = parse_lottie_transform(ks_val, false, false, time, ctx)?;
    Ok((lottie_transform_to_track(&lt), opacity))
}

/// Estimates the maximum scale factor of `lt` across its keyframes (clamped to `>= 1.0` when used
/// for curve flattening).
pub(super) fn estimate_lottie_max_scale(lt: &LottieTransform) -> f32 {
    let mut best = 1.0f32;
    let mut check = |s: [f32; 2]| {
        let m = s[0].abs().max(s[1].abs());
        if m.is_finite() && m > best {
            best = m;
        }
    };
    check(lt.scale.sample(0.0));
    if !lt.scale.is_constant() {
        let mut times = Vec::new();
        lt.scale.collect_key_times(&mut times);
        for t in times {
            check(lt.scale.sample(t as f64));
        }
    }
    best.clamp(1.0, 256.0)
}