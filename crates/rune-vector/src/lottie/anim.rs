//! Bodymovin animated property decoding (`Track<T>`, cubic Bézier easings, per-axis easings,
//! hold keyframes, split dimensions, 3D spatial motion paths, sRGB colours, and Bézier paths).

use std::sync::Arc;

use rune_core::color::{Color, srgb_encode};
use rune_json::Value;
use rune_motion::Easing;
use rune_shape::Path;

use super::super::track::eval::{
    SpatialKey, SpatialTrack, SrgbColorKey, build_cubic_arc_table_3d, pair_vec2_track,
    spatial_vec2_track, split_easing_subrange, srgb_color_track,
};
use super::super::track::{PreStart, Track, TrackEasing, TrackKey, VectorLerp};
use super::limits::{LottieError, LottieLimits, LottieWarning, LottieWarningKind};
use super::parse::{
    JsonObj, RawBezier, field_array, field_bool, field_f64, field_obj, flatten_raw_bezier,
    flatten_raw_bezier_uniform, obj_get, obj_has, parse_raw_bezier, parse_vec2, parse_vec3,
    srgb_array_to_color, srgb_array_to_raw, val_f32,
};

pub(super) const EPS_T: f64 = 1e-6;

/// Maps local composition/precomp frames into root scene seconds.
#[derive(Clone, Copy, Debug)]
pub(super) struct TimeMap {
    pub comp_ip: f64,
    pub frame_rate: f64,
    pub offset_frames: f64,
    pub stretch: f64,
}

impl TimeMap {
    #[inline]
    pub(super) fn frame_to_raw_secs(self, frame: f64) -> f64 {
        let root_frame = self.offset_frames + frame * self.stretch;
        (root_frame - self.comp_ip) / self.frame_rate
    }

    #[inline]
    pub(super) fn child(self, st_frames: f64, stretch: f64) -> Self {
        let sr = if stretch.is_finite() && stretch.abs() > 1e-6 { stretch } else { 1.0 };
        Self {
            comp_ip: self.comp_ip,
            frame_rate: self.frame_rate,
            offset_frames: self.offset_frames + st_frames * self.stretch,
            stretch: self.stretch * sr,
        }
    }
}

/// Shared lowering budget and deduplicated warning collector.
pub(super) struct LowerCtx<'a> {
    pub limits: &'a LottieLimits,
    pub layers_seen: usize,
    pub shapes_seen: usize,
    pub keys_seen: usize,
    pub vertices_seen: usize,
    /// Accumulated ancestor maximum scale factor (`>= 1.0`) for scale-aware curve flattening.
    pub flatten_scale: f32,
    pub drawable_image_ids: Vec<String>,
    walk_steps: usize,
    max_walk_steps: usize,
    warnings: Vec<LottieWarning>,
}

impl<'a> LowerCtx<'a> {
    pub(super) fn new(limits: &'a LottieLimits) -> Self {
        let max_walk_steps = limits
            .max_shapes
            .saturating_mul(16)
            .max(limits.max_layers.saturating_mul(16))
            .max(4_096);
        Self {
            limits,
            layers_seen: 0,
            shapes_seen: 0,
            keys_seen: 0,
            vertices_seen: 0,
            flatten_scale: 1.0,
            drawable_image_ids: Vec::new(),
            walk_steps: 0,
            max_walk_steps,
            warnings: Vec::new(),
        }
    }

    pub(super) fn record_drawable_image(&mut self, id: &str) {
        if !self.drawable_image_ids.iter().any(|s| s == id) {
            self.drawable_image_ids.push(id.to_owned());
        }
    }

    pub(super) fn count_layers(&mut self, n: usize) -> Result<(), LottieError> {
        let next = self
            .layers_seen
            .checked_add(n)
            .ok_or(LottieError::LayerLimitExceeded { max: self.limits.max_layers })?;
        if next > self.limits.max_layers {
            return Err(LottieError::LayerLimitExceeded { max: self.limits.max_layers });
        }
        self.layers_seen = next;
        Ok(())
    }

    pub(super) fn count_walk_steps(&mut self, n: usize) -> Result<(), LottieError> {
        let next = self
            .walk_steps
            .checked_add(n)
            .ok_or(LottieError::ShapeLimitExceeded { max: self.limits.max_shapes })?;
        if next > self.max_walk_steps {
            return Err(LottieError::ShapeLimitExceeded { max: self.limits.max_shapes });
        }
        self.walk_steps = next;
        Ok(())
    }

    pub(super) fn count_shape(&mut self) -> Result<(), LottieError> {
        self.count_shapes(1)
    }

    pub(super) fn count_shapes(&mut self, n: usize) -> Result<(), LottieError> {
        let next = self
            .shapes_seen
            .checked_add(n)
            .ok_or(LottieError::ShapeLimitExceeded { max: self.limits.max_shapes })?;
        if next > self.limits.max_shapes {
            return Err(LottieError::ShapeLimitExceeded { max: self.limits.max_shapes });
        }
        self.shapes_seen = next;
        Ok(())
    }

    pub(super) fn count_keyframes(&mut self, n: usize) -> Result<(), LottieError> {
        let next = self
            .keys_seen
            .checked_add(n)
            .ok_or(LottieError::KeyframeLimitExceeded { max: self.limits.max_total_keyframes })?;
        if next > self.limits.max_total_keyframes {
            return Err(LottieError::KeyframeLimitExceeded {
                max: self.limits.max_total_keyframes,
            });
        }
        self.keys_seen = next;
        Ok(())
    }

    pub(super) fn count_vertices(&mut self, n: usize) -> Result<(), LottieError> {
        let next = self
            .vertices_seen
            .checked_add(n)
            .ok_or(LottieError::VertexLimitExceeded { max: self.limits.max_total_vertices })?;
        if next > self.limits.max_total_vertices {
            return Err(LottieError::VertexLimitExceeded {
                max: self.limits.max_total_vertices,
            });
        }
        self.vertices_seen = next;
        Ok(())
    }

    pub(super) fn warn(&mut self, kind: LottieWarningKind, detail: &str) {
        if let Some(existing) = self.warnings.iter_mut().find(|w| w.kind == kind) {
            existing.count += 1;
        } else {
            self.warnings.push(LottieWarning { kind, count: 1, detail: detail.to_owned() });
        }
    }

    pub(super) fn into_parts(self) -> (Vec<LottieWarning>, Vec<String>) {
        (self.warnings, self.drawable_image_ids)
    }
}

/// Counts flattened vertices owned by a single [`Path`].
pub(super) fn path_vertex_count(path: &Path) -> usize {
    path.subpaths.iter().map(|s| s.points.len()).fold(0usize, usize::saturating_add)
}

/// Counts flattened vertices owned across all keyframes (or constant pose) of a [`Track<Path>`].
pub(super) fn path_track_vertex_count(track: &Track<Path>) -> usize {
    if let Some(p) = track.as_constant() {
        return path_vertex_count(p);
    }
    track
        .iter_keys()
        .map(|k| path_vertex_count(&k.value))
        .fold(0usize, usize::saturating_add)
}

pub(super) fn check_expression(prop: &JsonObj, ctx: &mut LowerCtx<'_>) {
    if let Some(Value::String(expr)) = obj_get(prop, "x")
        && !expr.trim().is_empty()
    {
        ctx.warn(LottieWarningKind::ExpressionIgnored, "property expressions are ignored");
    }
}

pub(super) fn is_animated_prop(prop: &JsonObj) -> bool {
    if field_bool(prop, "a") {
        return true;
    }
    if let Some(arr) = field_array(prop, "k")
        && let Some(first) = arr.first().and_then(Value::as_object)
        && obj_has(first, "t")
    {
        return true;
    }
    false
}

#[inline]
fn f64_sort_key(v: f64) -> u64 {
    let bits = v.to_bits();
    let mask = if bits & (1u64 << 63) != 0 { u64::MAX } else { 1u64 << 63 };
    bits ^ mask
}

fn handle_f32_at(v: &Value, axis: usize) -> Option<f32> {
    match v {
        Value::Int(_) | Value::Uint(_) | Value::Float(_) => val_f32(v),
        Value::Array(arr) => arr.get(axis).or_else(|| arr.last()).and_then(val_f32),
        _ => None,
    }
}

pub(super) fn parse_keyframe_easing(kf: &JsonObj) -> TrackEasing {
    parse_keyframe_easing_axis(kf, 0)
}

pub(super) fn parse_keyframe_easing_axis(kf: &JsonObj, axis: usize) -> TrackEasing {
    if field_bool(kf, "h") {
        return TrackEasing::Hold;
    }
    let Some(o) = field_obj(kf, "o") else { return TrackEasing::Linear };
    let Some(i) = field_obj(kf, "i") else { return TrackEasing::Linear };
    let Some(ox) = obj_get(o, "x").and_then(|v| handle_f32_at(v, axis)) else { return TrackEasing::Linear };
    let Some(oy) = obj_get(o, "y").and_then(|v| handle_f32_at(v, axis)) else { return TrackEasing::Linear };
    let Some(ix) = obj_get(i, "x").and_then(|v| handle_f32_at(v, axis)) else { return TrackEasing::Linear };
    let Some(iy) = obj_get(i, "y").and_then(|v| handle_f32_at(v, axis)) else { return TrackEasing::Linear };
    let ox = ox.clamp(0.0, 1.0);
    let ix = ix.clamp(0.0, 1.0);
    if (ox - oy).abs() <= 1e-4 && (ix - iy).abs() <= 1e-4 {
        TrackEasing::Linear
    } else {
        TrackEasing::from(Easing::cubic(ox, oy, ix, iy))
    }
}

struct RawKey<T> {
    time: f64,
    value: T,
    easing: TrackEasing,
}

/// Converts raw signed-second keyframes into a non-negative [`Track<T>`], splitting any eased
/// segment that began before `t = 0.0` (`ip`) via de Casteljau (or wrapping in `PreStart` when
/// the remaining output delta is near zero) so the ease never restarts at `t = 0`.
fn build_track_from_raw<T: VectorLerp>(mut keys: Vec<RawKey<T>>, default: T) -> Track<T> {
    if keys.len() <= 1 {
        return Track::constant(keys.pop().map_or(default, |k| k.value));
    }
    rune_core::sort::sort_by_u64_key_stable(&mut keys, |k| f64_sort_key(k.time));
    let mut out: Vec<TrackKey<T>> = Vec::with_capacity(keys.len());
    let mut pre_start: Option<(f64, T, TrackEasing, f64, T)> = None;
    let mut started = false;
    for idx in 0..keys.len() {
        let cur = &keys[idx];
        if cur.time >= -EPS_T {
            if !started && idx > 0 {
                let prev = &keys[idx - 1];
                let span = cur.time - prev.time;
                if prev.time < -EPS_T && cur.time > EPS_T && span > EPS_T {
                    let u = (-prev.time / span).clamp(0.0, 1.0);
                    let eased = prev.easing.eval(u, span);
                    let v0 = prev.value.lerp(&cur.value, eased);
                    if let Some(sub_ease) = split_easing_subrange(prev.easing, u, 1.0) {
                        out.push(TrackKey::with_easing(0.0, v0, sub_ease));
                    } else {
                        pre_start = Some((
                            prev.time,
                            prev.value.clone(),
                            prev.easing,
                            cur.time,
                            cur.value.clone(),
                        ));
                    }
                }
            }
            started = true;
            out.push(TrackKey::with_easing(
                cur.time.max(0.0) as f32,
                cur.value.clone(),
                cur.easing,
            ));
        }
    }
    if out.is_empty() {
        return match keys.pop() {
            Some(last) => Track::constant(last.value),
            None => Track::constant(default),
        };
    }
    let rest = Track::try_from_keys(out).unwrap_or_else(|| Track::constant(default));
    match pre_start {
        Some((prev_t, prev_v, prev_easing, cur_t, cur_v)) => {
            Track::from_pre_start(PreStart { prev_t, prev_v, prev_easing, cur_t, cur_v, rest })
        }
        None => rest,
    }
}

fn extract_scalar(v: &Value) -> Option<f32> {
    match v {
        Value::Int(_) | Value::Uint(_) | Value::Float(_) => val_f32(v),
        Value::Array(arr) => arr.first().and_then(val_f32),
        _ => None,
    }
}

fn extract_axis(v: &Value, axis: usize) -> Option<f32> {
    v.as_array()?.get(axis).and_then(val_f32)
}

/// Decodes a static or animated Bodymovin scalar property into `Track<f32>`, multiplying by `scale`.
pub(super) fn parse_scalar_track(
    prop_val: Option<&Value>,
    default: f32,
    scale: f32,
    time: TimeMap,
    ctx: &mut LowerCtx<'_>,
) -> Result<Track<f32>, LottieError> {
    let Some(prop_val) = prop_val else {
        return Ok(Track::constant(default * scale));
    };
    if let Some(n) = extract_scalar(prop_val) {
        return Ok(Track::constant(n * scale));
    }
    let Some(prop) = prop_val.as_object() else {
        return Ok(Track::constant(default * scale));
    };
    check_expression(prop, ctx);
    let Some(k) = obj_get(prop, "k") else {
        return Ok(Track::constant(default * scale));
    };
    if !is_animated_prop(prop) {
        let v = extract_scalar(k).unwrap_or(default);
        return Ok(Track::constant(v * scale));
    }
    let Some(arr) = k.as_array() else {
        return Ok(Track::constant(default * scale));
    };
    if arr.len() > ctx.limits.max_keyframes {
        return Err(LottieError::KeyframeLimitExceeded { max: ctx.limits.max_keyframes });
    }
    ctx.count_keyframes(arr.len())?;
    let mut raw: Vec<RawKey<f32>> = Vec::with_capacity(arr.len());
    for (idx, item) in arr.iter().enumerate() {
        let Some(kf) = item.as_object() else { continue };
        let Some(frame) = field_f64(kf, "t") else { continue };
        let start_val = obj_get(kf, "s")
            .and_then(extract_scalar)
            .or_else(|| {
                idx.checked_sub(1)
                    .and_then(|p| arr.get(p))
                    .and_then(Value::as_object)
                    .and_then(|p| obj_get(p, "e"))
                    .and_then(extract_scalar)
            })
            .unwrap_or(default);
        raw.push(RawKey {
            time: time.frame_to_raw_secs(frame),
            value: start_val * scale,
            easing: parse_keyframe_easing(kf),
        });
    }
    Ok(build_track_from_raw(raw, default * scale))
}

/// Decodes a single component `axis` (e.g. `z = 2`, or `or` axes `0, 1, 2`) from a multi-component
/// Bodymovin property, honoring per-axis easing.
pub(super) fn parse_vec_axis_track(
    prop_val: Option<&Value>,
    axis: usize,
    default: f32,
    scale: f32,
    time: TimeMap,
    ctx: &mut LowerCtx<'_>,
) -> Result<Track<f32>, LottieError> {
    let Some(prop_val) = prop_val else {
        return Ok(Track::constant(default * scale));
    };
    if let Some(v) = extract_axis(prop_val, axis) {
        return Ok(Track::constant(v * scale));
    }
    let Some(prop) = prop_val.as_object() else {
        return Ok(Track::constant(default * scale));
    };
    if field_bool(prop, "s") {
        let key = match axis { 0 => "x", 1 => "y", _ => "z" };
        return parse_scalar_track(obj_get(prop, key), default, scale, time, ctx);
    }
    let Some(k) = obj_get(prop, "k") else {
        return Ok(Track::constant(default * scale));
    };
    if !is_animated_prop(prop) {
        return Ok(Track::constant(extract_axis(k, axis).unwrap_or(default) * scale));
    }
    let Some(arr) = k.as_array() else {
        return Ok(Track::constant(default * scale));
    };
    if arr.len() > ctx.limits.max_keyframes {
        return Err(LottieError::KeyframeLimitExceeded { max: ctx.limits.max_keyframes });
    }
    ctx.count_keyframes(arr.len())?;
    let mut raw = Vec::with_capacity(arr.len());
    for (idx, item) in arr.iter().enumerate() {
        let Some(kf) = item.as_object() else { continue };
        let Some(frame) = field_f64(kf, "t") else { continue };
        let v = obj_get(kf, "s")
            .and_then(|s| extract_axis(s, axis))
            .or_else(|| {
                idx.checked_sub(1)
                    .and_then(|p| arr.get(p))
                    .and_then(Value::as_object)
                    .and_then(|p| obj_get(p, "e"))
                    .and_then(|e| extract_axis(e, axis))
            })
            .unwrap_or(default);
        raw.push(RawKey {
            time: time.frame_to_raw_secs(frame),
            value: v * scale,
            easing: parse_keyframe_easing_axis(kf, axis),
        });
    }
    Ok(build_track_from_raw(raw, default * scale))
}

#[inline]
fn is_nonzero_vec3(v: [f32; 3]) -> bool {
    v[0].abs() > 1e-4 || v[1].abs() > 1e-4 || v[2].abs() > 1e-4
}

/// Decodes a static, animated, or split-dimension (`s: true`) Bodymovin 2D property into
/// `Track<[f32; 2]>`, preserving exact per-axis easing and 3D spatial Bézier arc-length timing.
pub(super) fn parse_vec2_track(
    prop_val: Option<&Value>,
    default: [f32; 2],
    scale: f32,
    time: TimeMap,
    ctx: &mut LowerCtx<'_>,
) -> Result<Track<[f32; 2]>, LottieError> {
    Ok(parse_vec2_with_spatial(prop_val, default, scale, time, ctx)?.0)
}

/// Like [`parse_vec2_track`], also returning the shared 3D [`SpatialTrack`] when the property has
/// spatial Bézier tangents (`to` / `ti`) so 3D layers and `ao: 1` auto-orient can sample `z` and
/// exact path tangents.
pub(super) fn parse_vec2_with_spatial(
    prop_val: Option<&Value>,
    default: [f32; 2],
    scale: f32,
    time: TimeMap,
    ctx: &mut LowerCtx<'_>,
) -> Result<(Track<[f32; 2]>, Option<Arc<SpatialTrack>>), LottieError> {
    let scaled_default = [default[0] * scale, default[1] * scale];
    let Some(prop_val) = prop_val else {
        return Ok((Track::constant(scaled_default), None));
    };
    if let Some(v) = parse_vec2(prop_val) {
        return Ok((Track::constant([v[0] * scale, v[1] * scale]), None));
    }
    let Some(prop) = prop_val.as_object() else {
        return Ok((Track::constant(scaled_default), None));
    };
    check_expression(prop, ctx);
    if field_bool(prop, "s") && (obj_has(prop, "x") || obj_has(prop, "y")) {
        let tx = parse_scalar_track(obj_get(prop, "x"), default[0], scale, time, ctx)?;
        let ty = parse_scalar_track(obj_get(prop, "y"), default[1], scale, time, ctx)?;
        if tx.is_constant() && ty.is_constant() {
            return Ok((Track::constant([tx.sample(0.0), ty.sample(0.0)]), None));
        }
        return Ok((pair_vec2_track(tx, ty), None));
    }
    let Some(k) = obj_get(prop, "k") else {
        return Ok((Track::constant(scaled_default), None));
    };
    if !is_animated_prop(prop) {
        let v = parse_vec2(k).unwrap_or(default);
        return Ok((Track::constant([v[0] * scale, v[1] * scale]), None));
    }
    let Some(arr) = k.as_array() else {
        return Ok((Track::constant(scaled_default), None));
    };
    if arr.len() > ctx.limits.max_keyframes {
        return Err(LottieError::KeyframeLimitExceeded { max: ctx.limits.max_keyframes });
    }
    ctx.count_keyframes(arr.len())?;

    let mut keys: Vec<(f64, [f32; 3], TrackEasing, TrackEasing, [f32; 3], [f32; 3])> =
        Vec::with_capacity(arr.len());
    let mut any_spatial = false;
    let mut any_split_ease = false;
    for (idx, item) in arr.iter().enumerate() {
        let Some(kf) = item.as_object() else { continue };
        let Some(frame) = field_f64(kf, "t") else { continue };
        let start = obj_get(kf, "s")
            .and_then(parse_vec3)
            .or_else(|| {
                idx.checked_sub(1)
                    .and_then(|p| arr.get(p))
                    .and_then(Value::as_object)
                    .and_then(|p| obj_get(p, "e"))
                    .and_then(parse_vec3)
            })
            .unwrap_or([default[0], default[1], 0.0]);
        let to = obj_get(kf, "to").and_then(parse_vec3).unwrap_or([0.0; 3]);
        let ti = obj_get(kf, "ti").and_then(parse_vec3).unwrap_or([0.0; 3]);
        let ex = parse_keyframe_easing_axis(kf, 0);
        let ey = parse_keyframe_easing_axis(kf, 1);
        if ex != ey {
            any_split_ease = true;
        }
        let to_s = [to[0] * scale, to[1] * scale, to[2] * scale];
        let ti_s = [ti[0] * scale, ti[1] * scale, ti[2] * scale];
        if !matches!(ex, TrackEasing::Hold) && (is_nonzero_vec3(to_s) || is_nonzero_vec3(ti_s)) {
            any_spatial = true;
        }
        keys.push((
            time.frame_to_raw_secs(frame),
            [start[0] * scale, start[1] * scale, start[2] * scale],
            ex,
            ey,
            to_s,
            ti_s,
        ));
    }

    if keys.len() <= 1 {
        let v = keys.first().map_or(scaled_default, |k| [k.1[0], k.1[1]]);
        return Ok((Track::constant(v), None));
    }

    if any_spatial {
        rune_core::sort::sort_by_u64_key_stable(&mut keys, |k| f64_sort_key(k.0));
        let mut skeys = Vec::with_capacity(keys.len());
        for i in 0..keys.len() {
            let (t0, p0, ex, _, to, ti) = keys[i];
            let arc = if i + 1 < keys.len()
                && !matches!(ex, TrackEasing::Hold)
                && (is_nonzero_vec3(to) || is_nonzero_vec3(ti))
                && keys[i + 1].0 - t0 > EPS_T
            {
                let p1 = keys[i + 1].1;
                let c1 = [p0[0] + to[0], p0[1] + to[1], p0[2] + to[2]];
                let c2 = [p1[0] + ti[0], p1[1] + ti[1], p1[2] + ti[2]];
                // Charge a modest budget weight for the 151-float arc-length table.
                ctx.count_keyframes(4)?;
                Some(build_cubic_arc_table_3d(p0, c1, c2, p1))
            } else {
                None
            };
            skeys.push(SpatialKey { time: t0, pos: p0, easing: ex, to, ti, arc });
        }
        let spatial = SpatialTrack { keys: skeys };
        let shared = Arc::new(spatial.clone());
        return Ok((spatial_vec2_track(spatial), Some(shared)));
    }

    if any_split_ease {
        let rx: Vec<RawKey<f32>> = keys
            .iter()
            .map(|&(t, p, ex, _, _, _)| RawKey { time: t, value: p[0], easing: ex })
            .collect();
        let ry: Vec<RawKey<f32>> = keys
            .iter()
            .map(|&(t, p, _, ey, _, _)| RawKey { time: t, value: p[1], easing: ey })
            .collect();
        let tx = build_track_from_raw(rx, scaled_default[0]);
        let ty = build_track_from_raw(ry, scaled_default[1]);
        return Ok((pair_vec2_track(tx, ty), None));
    }

    let raw: Vec<RawKey<[f32; 2]>> = keys
        .into_iter()
        .map(|(t, p, ex, _, _, _)| RawKey { time: t, value: [p[0], p[1]], easing: ex })
        .collect();
    Ok((build_track_from_raw(raw, scaled_default), None))
}

/// Decodes a static or animated Bodymovin sRGB colour property into `Track<Color>`, interpolating
/// animated colours linearly in sRGB to match After Effects and lottie-web.
pub(super) fn parse_color_track(
    prop_val: Option<&Value>,
    default: Color,
    time: TimeMap,
    ctx: &mut LowerCtx<'_>,
) -> Result<Track<Color>, LottieError> {
    let Some(prop_val) = prop_val else {
        return Ok(Track::constant(default));
    };
    let Some(prop) = prop_val.as_object() else {
        if let Some(arr) = prop_val.as_array()
            && let Some(c) = srgb_array_to_color(arr)
        {
            return Ok(Track::constant(c));
        }
        return Ok(Track::constant(default));
    };
    check_expression(prop, ctx);
    let Some(k) = obj_get(prop, "k") else {
        return Ok(Track::constant(default));
    };
    if !is_animated_prop(prop) {
        let c = k.as_array().and_then(srgb_array_to_color).unwrap_or(default);
        return Ok(Track::constant(c));
    }
    let Some(arr) = k.as_array() else {
        return Ok(Track::constant(default));
    };
    if arr.len() > ctx.limits.max_keyframes {
        return Err(LottieError::KeyframeLimitExceeded { max: ctx.limits.max_keyframes });
    }
    ctx.count_keyframes(arr.len())?;
    let def_srgb = [
        srgb_encode(default.r.clamp(0.0, 1.0)),
        srgb_encode(default.g.clamp(0.0, 1.0)),
        srgb_encode(default.b.clamp(0.0, 1.0)),
        default.a.clamp(0.0, 1.0),
    ];
    let mut keys: Vec<SrgbColorKey> = Vec::with_capacity(arr.len());
    for (idx, item) in arr.iter().enumerate() {
        let Some(kf) = item.as_object() else { continue };
        let Some(frame) = field_f64(kf, "t") else { continue };
        let srgb = obj_get(kf, "s")
            .and_then(Value::as_array)
            .and_then(srgb_array_to_raw)
            .or_else(|| {
                idx.checked_sub(1)
                    .and_then(|p| arr.get(p))
                    .and_then(Value::as_object)
                    .and_then(|p| obj_get(p, "e"))
                    .and_then(Value::as_array)
                    .and_then(srgb_array_to_raw)
            })
            .unwrap_or(def_srgb);
        keys.push(SrgbColorKey {
            time: time.frame_to_raw_secs(frame),
            srgb,
            easing: parse_keyframe_easing(kf),
        });
    }
    if keys.is_empty() {
        return Ok(Track::constant(default));
    }
    rune_core::sort::sort_by_u64_key_stable(&mut keys, |k| f64_sort_key(k.time));
    if keys.len() == 1 {
        let t = srgb_color_track(keys);
        return Ok(Track::constant(t.sample(0.0)));
    }
    Ok(srgb_color_track(keys))
}

/// Decodes a static or animated Bodymovin Bézier shape (`ks` / `pt`) into `Track<Path>`.
pub(super) fn parse_path_track(
    prop_val: Option<&Value>,
    reverse: bool,
    time: TimeMap,
    ctx: &mut LowerCtx<'_>,
) -> Result<Track<Path>, LottieError> {
    parse_path_track_rounded(prop_val, reverse, None, None, time, ctx)
}

/// Like [`parse_path_track`], optionally applying `rd` and recording exact sharp-corner tangents.
pub(super) fn parse_path_track_rounded(
    prop_val: Option<&Value>,
    reverse: bool,
    round_radius: Option<&Track<f32>>,
    out_corners: Option<&mut Option<Box<crate::scene::ext::CornerTangents>>>,
    time: TimeMap,
    ctx: &mut LowerCtx<'_>,
) -> Result<Track<Path>, LottieError> {
    let Some(prop) = prop_val.and_then(Value::as_object) else {
        return Ok(Track::constant(Path::new()));
    };
    check_expression(prop, ctx);
    let Some(k) = obj_get(prop, "k") else {
        return Ok(Track::constant(Path::new()));
    };
    let sc = ctx.flatten_scale.clamp(1.0, 256.0);
    if !is_animated_prop(prop) {
        let Some(raw) = parse_raw_bezier(k, reverse, ctx)? else {
            return Ok(Track::constant(Path::new()));
        };
        if let Some(rr) = round_radius {
            if rr.is_constant() {
                let r = rr.sample(0.0);
                let b = if r > 1e-4 { raw.rounded(r) } else { raw };
                return Ok(Track::constant(flatten_raw_bezier(&b, ctx)?));
            }
            let mut times = Vec::new();
            rr.collect_key_times(&mut times);
            rune_core::sort::small_sort_unstable_by(&mut times, |a, b| a.total_cmp(b).is_lt());
            times.dedup_by(|a, b| (*a - *b).abs() <= 1e-4);
            super::lower::masks::cap_times_preserving_span(&mut times, ctx.limits.max_keyframes);
            let mut keys = Vec::with_capacity(times.len());
            for (i, &t) in times.iter().enumerate() {
                let r = rr.sample(t as f64).max(0.0);
                let b = if r > 1e-4 { raw.rounded(r) } else { raw.rounded(0.0) };
                let p = flatten_raw_bezier(&b, ctx)?;
                let ease = times
                    .get(i + 1)
                    .and_then(|&nt| super::lower::masks::segment_easing_at(rr, t as f64, nt as f64))
                    .unwrap_or(TrackEasing::Linear);
                keys.push(TrackKey::with_easing(t, p, ease));
            }
            return Ok(Track::try_from_keys(keys).unwrap_or_else(|| Track::constant(Path::new())));
        }
        if let Some(slot) = out_corners && raw.has_sharp_curved_corner() {
            *slot = Some(Box::new(crate::scene::ext::CornerTangents::Static(raw.sharp_curved_corners())));
        }
        return Ok(Track::constant(flatten_raw_bezier(&raw, ctx)?));
    }
    let Some(arr) = k.as_array() else {
        return Ok(Track::constant(Path::new()));
    };
    if arr.len() > ctx.limits.max_keyframes {
        return Err(LottieError::KeyframeLimitExceeded { max: ctx.limits.max_keyframes });
    }
    ctx.count_keyframes(arr.len())?;
    let mut parsed: Vec<(f64, Option<RawBezier>, TrackEasing)> = Vec::with_capacity(arr.len());
    for (idx, item) in arr.iter().enumerate() {
        let Some(kf) = item.as_object() else { continue };
        let Some(frame) = field_f64(kf, "t") else { continue };
        let t = time.frame_to_raw_secs(frame);
        let shape_val = obj_get(kf, "s").or_else(|| {
            idx.checked_sub(1)
                .and_then(|p| arr.get(p))
                .and_then(Value::as_object)
                .and_then(|p| obj_get(p, "e"))
        });
        let mut bez = match shape_val {
            Some(v) => parse_raw_bezier(v, reverse, ctx)?,
            None => None,
        };
        if let (Some(b), Some(rr)) = (&bez, round_radius) {
            let r = rr.sample(t.max(0.0));
            if r > 1e-4 {
                bez = Some(b.rounded(r));
            }
        }
        parsed.push((t, bez, parse_keyframe_easing(kf)));
    }
    let uniform_steps: Option<Vec<usize>> = if parsed.len() >= 2
        && let Some((_, Some(first), _)) = parsed.first()
        && first.verts.len() >= 2
        && parsed.iter().all(|(_, b, _)| {
            b.as_ref()
                .is_some_and(|r| r.verts.len() == first.verts.len() && r.closed == first.closed)
        })
    {
        let segs = first.seg_count();
        let mut steps = vec![1usize; segs];
        let mut any_curved = false;
        for (_, b, _) in &parsed {
            if let Some(r) = b {
                for (i, slot) in steps.iter_mut().enumerate() {
                    let s = r.seg_steps(i, sc);
                    if s > 1 {
                        any_curved = true;
                        *slot = (*slot).max(s);
                    }
                }
            }
        }
        any_curved.then_some(steps)
    } else {
        None
    };
    if let Some(slot) = out_corners && uniform_steps.is_some() && parsed.iter().any(|(_, b, _)| b.as_ref().is_some_and(RawBezier::has_sharp_curved_corner)) {
        let mut ck: Vec<_> = parsed.iter().filter_map(|(t, b, e)| b.as_ref().map(|r| crate::scene::ext::CornerTangentKey { time: *t, easing: *e, anchors: r.anchor_tangents() })).collect();
        rune_core::sort::sort_by_u64_key_stable(&mut ck, |k| f64_sort_key(k.time));
        *slot = Some(Box::new(crate::scene::ext::CornerTangents::Animated(ck)));
    }
    let mut raw: Vec<RawKey<Path>> = Vec::with_capacity(parsed.len());
    for (t, bez, easing) in parsed {
        let path = match (bez, uniform_steps.as_deref()) {
            (Some(r), Some(steps)) => flatten_raw_bezier_uniform(&r, steps, ctx)?,
            (Some(r), None) => flatten_raw_bezier(&r, ctx)?,
            (None, _) => Path::new(),
        };
        raw.push(RawKey { time: t, value: path, easing });
    }
    Ok(build_track_from_raw(raw, Path::new()))
}