//! Bodymovin animated property decoding (`Track<T>`, cubic Bézier easings, hold keyframes,
//! split dimensions, spatial motion paths, gradients, and decomposed `Transform2D` tracks).

use rune_motion::Easing;
use rune_json::Value;

use rune_core::color::Color;
use rune_shape::Path;

use super::compose::combine_pair_tracks;
use super::limits::{LottieError, LottieLimits, LottieWarning, LottieWarningKind};
use super::parse::{
    JsonObj, RawBezier, field_array, field_bool, field_f64, field_obj, flatten_raw_bezier,
    flatten_raw_bezier_uniform, obj_get, obj_has, parse_bezier_path, parse_raw_bezier, parse_vec2,
    srgb_array_to_color, val_f32,
};
use super::super::track::{Track, TrackEasing, TrackKey, VectorLerp};

const SPATIAL_SUBDIVS: usize = 24;
const ARC_LEN_SAMPLES: usize = 64;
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
            walk_steps: 0,
            max_walk_steps,
            warnings: Vec::new(),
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

    pub(super) fn into_warnings(self) -> Vec<LottieWarning> {
        self.warnings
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

fn first_handle_f32(v: &Value) -> Option<f32> {
    match v {
        Value::Int(_) | Value::Uint(_) | Value::Float(_) => val_f32(v),
        Value::Array(arr) => arr.first().and_then(val_f32),
        _ => None,
    }
}

pub(super) fn parse_keyframe_easing(kf: &JsonObj) -> TrackEasing {
    if field_bool(kf, "h") {
        return TrackEasing::Hold;
    }
    let Some(o) = field_obj(kf, "o") else {
        return TrackEasing::Linear;
    };
    let Some(i) = field_obj(kf, "i") else {
        return TrackEasing::Linear;
    };
    let Some(ox) = obj_get(o, "x").and_then(first_handle_f32) else {
        return TrackEasing::Linear;
    };
    let Some(oy) = obj_get(o, "y").and_then(first_handle_f32) else {
        return TrackEasing::Linear;
    };
    let Some(ix) = obj_get(i, "x").and_then(first_handle_f32) else {
        return TrackEasing::Linear;
    };
    let Some(iy) = obj_get(i, "y").and_then(first_handle_f32) else {
        return TrackEasing::Linear;
    };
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

/// Converts raw signed-second keyframes into a non-negative [`Track<T>`], preserving exact
/// interpolated values across `t = 0.0` when keyframes precede the composition `ip`.
fn build_track_from_raw<T: VectorLerp>(mut keys: Vec<RawKey<T>>, default: T) -> Track<T> {
    if keys.len() <= 1 {
        return Track::constant(keys.pop().map_or(default, |k| k.value));
    }
    // Keep stable sort so equal-timestamp keyframes preserve step-discontinuity order.
    rune_core::sort::sort_by_u64_key_stable(&mut keys, |k| {
        let bits = k.time.to_bits();
        let mask = if bits & (1u64 << 63) != 0 {
            u64::MAX
        } else {
            1u64 << 63
        };
        bits ^ mask
    });
    let mut out: Vec<TrackKey<T>> = Vec::with_capacity(keys.len());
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
                    out.push(TrackKey::with_easing(0.0, v0, prev.easing));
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
    Track::try_from_keys(out).unwrap_or_else(|| Track::constant(default))
}

fn extract_scalar(v: &Value) -> Option<f32> {
    match v {
        Value::Int(_) | Value::Uint(_) | Value::Float(_) => val_f32(v),
        Value::Array(arr) => arr.first().and_then(val_f32),
        _ => None,
    }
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
        let easing = parse_keyframe_easing(kf);
        raw.push(RawKey {
            time: time.frame_to_raw_secs(frame),
            value: start_val * scale,
            easing,
        });
    }
    Ok(build_track_from_raw(raw, default * scale))
}

fn eval_cubic_2d(p0: [f32; 2], c1: [f32; 2], c2: [f32; 2], p1: [f32; 2], u: f32) -> [f32; 2] {
    let inv = 1.0 - u;
    let b0 = inv * inv * inv;
    let b1 = 3.0 * inv * inv * u;
    let b2 = 3.0 * inv * u * u;
    let b3 = u * u * u;
    [
        b0 * p0[0] + b1 * c1[0] + b2 * c2[0] + b3 * p1[0],
        b0 * p0[1] + b1 * c1[1] + b2 * c2[1] + b3 * p1[1],
    ]
}

fn build_cubic_arc_table(
    p0: [f32; 2],
    c1: [f32; 2],
    c2: [f32; 2],
    p1: [f32; 2],
) -> [f32; ARC_LEN_SAMPLES + 1] {
    let mut cum = [0.0f32; ARC_LEN_SAMPLES + 1];
    let mut prev = p0;
    for (i, slot) in cum.iter_mut().enumerate().skip(1) {
        let u = i as f32 / ARC_LEN_SAMPLES as f32;
        let cur = eval_cubic_2d(p0, c1, c2, p1, u);
        let d = (cur[0] - prev[0]).hypot(cur[1] - prev[1]);
        *slot = if d.is_finite() { d } else { 0.0 };
        prev = cur;
    }
    for i in 1..=ARC_LEN_SAMPLES {
        cum[i] += cum[i - 1];
    }
    cum
}

/// Maps normalized arc-length fraction `s` in `0.0..=1.0` to the cubic Bézier parameter `u`,
/// matching lottie-web's constant-speed spatial motion-path parameterization.
fn arc_len_to_u(cum: &[f32; ARC_LEN_SAMPLES + 1], s: f32) -> f32 {
    let total = cum[ARC_LEN_SAMPLES];
    if !total.is_finite() || total <= 1e-6 {
        return s.clamp(0.0, 1.0);
    }
    if s <= 0.0 {
        return 0.0;
    }
    if s >= 1.0 {
        return 1.0;
    }
    let target = s * total;
    let hi = cum.partition_point(|&d| d < target).clamp(1, ARC_LEN_SAMPLES);
    let lo = hi - 1;
    let seg = cum[hi] - cum[lo];
    let frac = if seg > 1e-6 { ((target - cum[lo]) / seg).clamp(0.0, 1.0) } else { 0.0 };
    (lo as f32 + frac) / ARC_LEN_SAMPLES as f32
}

fn is_nonzero_vec2(v: [f32; 2]) -> bool {
    v[0].abs() > 1e-4 || v[1].abs() > 1e-4
}

/// Decodes a static, animated, or split-dimension (`s: true`) Bodymovin 2D property into
/// `Track<[f32; 2]>`, multiplying components by `scale`.
pub(super) fn parse_vec2_track(
    prop_val: Option<&Value>,
    default: [f32; 2],
    scale: f32,
    time: TimeMap,
    ctx: &mut LowerCtx<'_>,
) -> Result<Track<[f32; 2]>, LottieError> {
    let scaled_default = [default[0] * scale, default[1] * scale];
    let Some(prop_val) = prop_val else {
        return Ok(Track::constant(scaled_default));
    };
    if let Some(v) = parse_vec2(prop_val) {
        return Ok(Track::constant([v[0] * scale, v[1] * scale]));
    }
    let Some(prop) = prop_val.as_object() else {
        return Ok(Track::constant(scaled_default));
    };
    check_expression(prop, ctx);
    if field_bool(prop, "s") && (obj_has(prop, "x") || obj_has(prop, "y")) {
        let tx = parse_scalar_track(obj_get(prop, "x"), default[0], scale, time, ctx)?;
        let ty = parse_scalar_track(obj_get(prop, "y"), default[1], scale, time, ctx)?;
        return combine_pair_tracks(&tx, &ty, ctx);
    }
    let Some(k) = obj_get(prop, "k") else {
        return Ok(Track::constant(scaled_default));
    };
    if !is_animated_prop(prop) {
        let v = parse_vec2(k).unwrap_or(default);
        return Ok(Track::constant([v[0] * scale, v[1] * scale]));
    }
    let Some(arr) = k.as_array() else {
        return Ok(Track::constant(scaled_default));
    };
    if arr.len() > ctx.limits.max_keyframes {
        return Err(LottieError::KeyframeLimitExceeded { max: ctx.limits.max_keyframes });
    }
    ctx.count_keyframes(arr.len())?;
    let mut keys: Vec<(f64, [f32; 2], TrackEasing, [f32; 2], [f32; 2])> =
        Vec::with_capacity(arr.len());
    for (idx, item) in arr.iter().enumerate() {
        let Some(kf) = item.as_object() else { continue };
        let Some(frame) = field_f64(kf, "t") else { continue };
        let start = obj_get(kf, "s")
            .and_then(parse_vec2)
            .or_else(|| {
                idx.checked_sub(1)
                    .and_then(|p| arr.get(p))
                    .and_then(Value::as_object)
                    .and_then(|p| obj_get(p, "e"))
                    .and_then(parse_vec2)
            })
            .unwrap_or(default);
        let to = obj_get(kf, "to").and_then(parse_vec2).unwrap_or([0.0, 0.0]);
        let ti = obj_get(kf, "ti").and_then(parse_vec2).unwrap_or([0.0, 0.0]);
        keys.push((
            time.frame_to_raw_secs(frame),
            [start[0] * scale, start[1] * scale],
            parse_keyframe_easing(kf),
            [to[0] * scale, to[1] * scale],
            [ti[0] * scale, ti[1] * scale],
        ));
    }

    let mut raw: Vec<RawKey<[f32; 2]>> = Vec::with_capacity(keys.len());
    let max_keys = ctx.limits.max_keyframes;
    for idx in 0..keys.len() {
        let (t0, p0, easing, to, ti) = keys[idx];
        let has_spatial = idx + 1 < keys.len()
            && !matches!(easing, TrackEasing::Hold)
            && (is_nonzero_vec2(to) || is_nonzero_vec2(ti));
        if has_spatial && raw.len() + SPATIAL_SUBDIVS < max_keys {
            let (t1, p1, _, _, _) = keys[idx + 1];
            let span = t1 - t0;
            if span > EPS_T {
                ctx.count_keyframes(SPATIAL_SUBDIVS - 1)?;
                let c1 = [p0[0] + to[0], p0[1] + to[1]];
                let c2 = [p1[0] + ti[0], p1[1] + ti[1]];
                let arc = build_cubic_arc_table(p0, c1, c2, p1);
                raw.push(RawKey { time: t0, value: p0, easing: TrackEasing::Linear });
                for step in 1..SPATIAL_SUBDIVS {
                    let frac = step as f64 / SPATIAL_SUBDIVS as f64;
                    let eased = easing.eval(frac, span).clamp(0.0, 1.0);
                    let u = arc_len_to_u(&arc, eased);
                    raw.push(RawKey {
                        time: t0 + frac * span,
                        value: eval_cubic_2d(p0, c1, c2, p1, u),
                        easing: TrackEasing::Linear,
                    });
                }
                continue;
            }
        }
        raw.push(RawKey { time: t0, value: p0, easing });
    }
    Ok(build_track_from_raw(raw, scaled_default))
}

/// Decodes a static or animated Bodymovin sRGB colour property into `Track<Color>`.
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
    let mut raw: Vec<RawKey<Color>> = Vec::with_capacity(arr.len());
    for (idx, item) in arr.iter().enumerate() {
        let Some(kf) = item.as_object() else { continue };
        let Some(frame) = field_f64(kf, "t") else { continue };
        let c = obj_get(kf, "s")
            .and_then(Value::as_array)
            .and_then(srgb_array_to_color)
            .or_else(|| {
                idx.checked_sub(1)
                    .and_then(|p| arr.get(p))
                    .and_then(Value::as_object)
                    .and_then(|p| obj_get(p, "e"))
                    .and_then(Value::as_array)
                    .and_then(srgb_array_to_color)
            })
            .unwrap_or(default);
        raw.push(RawKey {
            time: time.frame_to_raw_secs(frame),
            value: c,
            easing: parse_keyframe_easing(kf),
        });
    }
    Ok(build_track_from_raw(raw, default))
}

/// Decodes a static or animated Bodymovin Bézier shape (`ks` / `pt`) into `Track<Path>`.
pub(super) fn parse_path_track(
    prop_val: Option<&Value>,
    reverse: bool,
    time: TimeMap,
    ctx: &mut LowerCtx<'_>,
) -> Result<Track<Path>, LottieError> {
    let Some(prop_val) = prop_val else {
        return Ok(Track::constant(Path::new()));
    };
    let Some(prop) = prop_val.as_object() else {
        return Ok(Track::constant(Path::new()));
    };
    check_expression(prop, ctx);
    let Some(k) = obj_get(prop, "k") else {
        return Ok(Track::constant(Path::new()));
    };
    if !is_animated_prop(prop) {
        let p = parse_bezier_path(k, reverse, ctx)?;
        return Ok(Track::constant(p));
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
        let shape_val = obj_get(kf, "s").or_else(|| {
            idx.checked_sub(1)
                .and_then(|p| arr.get(p))
                .and_then(Value::as_object)
                .and_then(|p| obj_get(p, "e"))
        });
        let bez = match shape_val {
            Some(v) => parse_raw_bezier(v, reverse, ctx)?,
            None => None,
        };
        parsed.push((time.frame_to_raw_secs(frame), bez, parse_keyframe_easing(kf)));
    }
    // When all keyframes share the same anchor count and closure and at least one segment curves,
    // flatten every keyframe with identical per-segment uniform parameter steps so vertex blending
    // reproduces exact Bézier control-point interpolation without chopping corners.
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
                    let s = r.seg_steps(i);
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
