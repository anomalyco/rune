//! Bounded iterative JSON parsing and low-level Bodymovin value helpers.

use rune_json::{JsonErrorKind, ParseOptions, Value};

use rune_core::color::{Color, hex as parse_hex_str, srgb_decode};
use rune_shape::Path;

use super::anim::LowerCtx;
use super::limits::{LottieError, LottieLimits};

/// Borrowed JSON object member slice ([`Value::Object`] payload).
pub(super) type JsonObj = [(String, Value)];

/// Looks up `key` in a JSON object slice (last matching key wins if duplicates exist).
#[inline]
pub(super) fn obj_get<'a>(obj: &'a JsonObj, key: &str) -> Option<&'a Value> {
    obj.iter().rev().find(|(k, _)| k == key).map(|(_, v)| v)
}

/// Returns `true` if `obj` contains at least one entry named `key`.
#[inline]
pub(super) fn obj_has(obj: &JsonObj, key: &str) -> bool {
    obj.iter().any(|(k, _)| k == key)
}

/// Parses UTF-8 JSON bytes into a [`Value`] while strictly enforcing byte size, container nesting
/// depth, and total value count during iterative parsing.
pub(super) fn parse_bounded_json(
    bytes: &[u8],
    limits: &LottieLimits,
) -> Result<Value, LottieError> {
    if bytes.len() > limits.max_bytes {
        return Err(LottieError::InputTooLarge { bytes: bytes.len(), max: limits.max_bytes });
    }
    let text = std::str::from_utf8(bytes).map_err(|e| LottieError::InvalidJson(e.to_string()))?;
    let options = ParseOptions::new()
        .max_depth(limits.max_json_depth)
        .max_values(limits.max_json_values);
    rune_json::parse_owned_with(text, options).map_err(|e| match e.kind {
        JsonErrorKind::MaxDepthExceeded => {
            LottieError::JsonDepthExceeded { max: limits.max_json_depth }
        }
        JsonErrorKind::MaxValuesExceeded => {
            LottieError::JsonNodeLimitExceeded { max: limits.max_json_values }
        }
        _ => LottieError::InvalidJson(e.to_string()),
    })
}

#[inline]
fn val_f64(v: &Value) -> Option<f64> {
    let n = v.as_f64()?;
    n.is_finite().then_some(n)
}

#[inline]
pub(super) fn val_f32(v: &Value) -> Option<f32> {
    let n = v.as_f64()? as f32;
    n.is_finite().then_some(n)
}

#[inline]
pub(super) fn field_f64(obj: &JsonObj, key: &str) -> Option<f64> {
    obj_get(obj, key).and_then(val_f64)
}

#[inline]
pub(super) fn field_f32(obj: &JsonObj, key: &str) -> Option<f32> {
    obj_get(obj, key).and_then(val_f32)
}

#[inline]
pub(super) fn field_i64(obj: &JsonObj, key: &str) -> Option<i64> {
    obj_get(obj, key).and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)))
}

#[inline]
pub(super) fn field_str<'a>(obj: &'a JsonObj, key: &str) -> Option<&'a str> {
    obj_get(obj, key).and_then(Value::as_str)
}

#[inline]
pub(super) fn field_bool(obj: &JsonObj, key: &str) -> bool {
    match obj_get(obj, key) {
        Some(Value::Bool(b)) => *b,
        Some(v) => v.as_i64().is_some_and(|i| i != 0),
        None => false,
    }
}

#[inline]
pub(super) fn field_array<'a>(obj: &'a JsonObj, key: &str) -> Option<&'a [Value]> {
    obj_get(obj, key).and_then(Value::as_array)
}

#[inline]
pub(super) fn field_obj<'a>(obj: &'a JsonObj, key: &str) -> Option<&'a JsonObj> {
    obj_get(obj, key).and_then(Value::as_object)
}

/// Decodes a Lottie sRGB color array (`[r, g, b]` or `[r, g, b, a]`, supporting both standard
/// `0.0..=1.0` and legacy `0..=255` exports) into Rune's linear sRGB [`Color`].
pub(super) fn srgb_array_to_raw(arr: &[Value]) -> Option<[f32; 4]> {
    let r = arr.first().and_then(val_f32)?;
    let g = arr.get(1).and_then(val_f32)?;
    let b = arr.get(2).and_then(val_f32)?;
    let a = arr.get(3).and_then(val_f32).unwrap_or(1.0);
    let max_rgb = r.max(g).max(b);
    Some(if max_rgb > 1.0 {
        [
            (r / 255.0).clamp(0.0, 1.0),
            (g / 255.0).clamp(0.0, 1.0),
            (b / 255.0).clamp(0.0, 1.0),
            if a > 1.0 { (a / 255.0).clamp(0.0, 1.0) } else { a.clamp(0.0, 1.0) },
        ]
    } else {
        [r.clamp(0.0, 1.0), g.clamp(0.0, 1.0), b.clamp(0.0, 1.0), a.clamp(0.0, 1.0)]
    })
}

pub(super) fn srgb_array_to_color(arr: &[Value]) -> Option<Color> {
    let [nr, ng, nb, na] = srgb_array_to_raw(arr)?;
    Some(Color { r: srgb_decode(nr), g: srgb_decode(ng), b: srgb_decode(nb), a: na })
}

/// Parses a `#RGB`, `#RRGGBB`, or `#RRGGBBAA` solid-layer colour string into linear sRGB [`Color`].
pub(super) fn parse_hex_color(s: &str) -> Option<Color> {
    parse_hex_str(s.trim())
}

/// Extracts a `[f32; 2]` pair from a JSON array `[x, y, ...]`.
pub(super) fn parse_vec2(v: &Value) -> Option<[f32; 2]> {
    let arr = v.as_array()?;
    let x = arr.first().and_then(val_f32)?;
    let y = arr.get(1).and_then(val_f32)?;
    Some([x, y])
}

/// Extracts a `[f32; 3]` triple from a JSON array `[x, y, z?]` (defaulting `z` to `0.0`).
pub(super) fn parse_vec3(v: &Value) -> Option<[f32; 3]> {
    let arr = v.as_array()?;
    let x = arr.first().and_then(val_f32)?;
    let y = arr.get(1).and_then(val_f32)?;
    let z = arr.get(2).and_then(val_f32).unwrap_or(0.0);
    Some([x, y, z])
}

/// Unflattened Bodymovin Bézier contour (`{ v, i, o, c }`) used to keep matching animated path
/// keyframes sampled at identical per-segment parameter values.
pub(super) struct RawBezier {
    pub(super) verts: Vec<[f32; 2]>,
    pub(super) ins: Vec<[f32; 2]>,
    pub(super) outs: Vec<[f32; 2]>,
    pub(super) closed: bool,
}

impl RawBezier {
    #[inline]
    pub(super) fn seg_count(&self) -> usize {
        let n = self.verts.len();
        if self.closed && n > 1 { n } else { n.saturating_sub(1) }
    }

    #[inline]
    pub(super) fn seg_is_line(&self, idx: usize) -> bool {
        let next = (idx + 1) % self.verts.len();
        let (o, i) = (self.outs[idx], self.ins[next]);
        o[0].abs() <= 1e-6 && o[1].abs() <= 1e-6 && i[0].abs() <= 1e-6 && i[1].abs() <= 1e-6
    }

    /// Suggested uniform subdivision count for segment `idx` (1 for straight lines, `4..=128` for
    /// curved cubics scaled by ancestor `scale`).
    pub(super) fn seg_steps(&self, idx: usize, scale: f32) -> usize {
        if self.seg_is_line(idx) {
            return 1;
        }
        let next = (idx + 1) % self.verts.len();
        let (p0, p1) = (self.verts[idx], self.verts[next]);
        let c1 = [p0[0] + self.outs[idx][0], p0[1] + self.outs[idx][1]];
        let c2 = [p1[0] + self.ins[next][0], p1[1] + self.ins[next][1]];
        let d1 = (c1[0] - p0[0]).hypot(c1[1] - p0[1]);
        let d2 = (c2[0] - p1[0]).hypot(c2[1] - p1[1]);
        let d3 = (c2[0] - c1[0]).hypot(c2[1] - c1[1]);
        let sc = if scale.is_finite() { scale.clamp(1.0, 256.0) } else { 1.0 };
        let poly_len = (d1 + d2 + d3) * sc;
        if !poly_len.is_finite() {
            return 8;
        }
        let cap = if sc > 1.01 { 128 } else { 32 };
        ((poly_len / 0.4).sqrt().ceil() as usize).clamp(4, cap)
    }

    /// Returns `true` when anchor `idx` is a non-smooth corner between two adjacent segments.
    fn is_sharp_corner(&self, idx: usize) -> bool {
        let n = self.verts.len();
        if n < 2 || (!self.closed && (idx == 0 || idx + 1 == n)) {
            return false;
        }
        let prev = if idx == 0 { n - 1 } else { idx - 1 };
        let next = (idx + 1) % n;
        let cur = self.verts[idx];
        let in_v = if self.ins[idx][0].hypot(self.ins[idx][1]) > 1e-5 {
            [-self.ins[idx][0], -self.ins[idx][1]]
        } else {
            [cur[0] - self.verts[prev][0], cur[1] - self.verts[prev][1]]
        };
        let out_v = if self.outs[idx][0].hypot(self.outs[idx][1]) > 1e-5 {
            self.outs[idx]
        } else {
            [self.verts[next][0] - cur[0], self.verts[next][1] - cur[1]]
        };
        let (li, lo) = (in_v[0].hypot(in_v[1]), out_v[0].hypot(out_v[1]));
        if li <= 1e-5 || lo <= 1e-5 {
            return false;
        }
        (in_v[0] * out_v[0] + in_v[1] * out_v[1]) / (li * lo) < 0.995
    }

    /// Returns `(anchor, in_tangent_vec, out_tangent_vec)` for every anchor (using raw Bézier
    /// handles when non-zero, else the adjacent chord).
    pub(super) fn anchor_tangents(&self) -> Vec<crate::scene::ext::AnchorTangent> {
        let n = self.verts.len();
        if n < 2 {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(n);
        for idx in 0..n {
            let prev = if idx == 0 { n - 1 } else { idx - 1 };
            let next = (idx + 1) % n;
            let cur = self.verts[idx];
            let in_v = if self.ins[idx][0].hypot(self.ins[idx][1]) > 1e-5 {
                [-self.ins[idx][0], -self.ins[idx][1]]
            } else {
                [cur[0] - self.verts[prev][0], cur[1] - self.verts[prev][1]]
            };
            let out_v = if self.outs[idx][0].hypot(self.outs[idx][1]) > 1e-5 {
                self.outs[idx]
            } else {
                [self.verts[next][0] - cur[0], self.verts[next][1] - cur[1]]
            };
            out.push((cur, in_v, out_v));
        }
        out
    }

    /// Returns `true` when at least one non-endpoint anchor is a sharp corner with a curved
    /// incoming or outgoing handle.
    pub(super) fn has_sharp_curved_corner(&self) -> bool {
        let n = self.verts.len();
        (0..n).any(|idx| {
            let curved = self.ins[idx][0].hypot(self.ins[idx][1]) > 1e-5
                || self.outs[idx][0].hypot(self.outs[idx][1]) > 1e-5;
            curved && self.is_sharp_corner(idx)
        })
    }

    /// Returns only sharp curved corners for static miter-stroke tangent checks.
    pub(super) fn sharp_curved_corners(&self) -> Vec<crate::scene::ext::AnchorTangent> {
        let all = self.anchor_tangents();
        all.into_iter()
            .enumerate()
            .filter(|&(idx, _)| {
                let curved = self.ins[idx][0].hypot(self.ins[idx][1]) > 1e-5
                    || self.outs[idx][0].hypot(self.outs[idx][1]) > 1e-5;
                curved && self.is_sharp_corner(idx)
            })
            .map(|(_, t)| t)
            .collect()
    }

    pub(super) fn rounded(&self, radius: f32) -> Self {
        let (verts, ins, outs) =
            crate::scene::ext::round_bezier_corners(&self.verts, &self.ins, &self.outs, self.closed, radius);
        Self { verts, ins, outs, closed: self.closed }
    }
}

/// Decodes a Bodymovin Bézier shape object (`{ v, i, o, c }`) without flattening, charging its
/// anchor vertices against `ctx`.
pub(super) fn parse_raw_bezier(
    val: &Value,
    reverse: bool,
    ctx: &mut LowerCtx<'_>,
) -> Result<Option<RawBezier>, LottieError> {
    let obj = match val {
        Value::Object(m) => m.as_slice(),
        Value::Array(arr) => match arr.first().and_then(Value::as_object) {
            Some(m) => m,
            None => return Ok(None),
        },
        _ => return Ok(None),
    };
    let Some(verts_raw) = field_array(obj, "v") else {
        return Ok(None);
    };
    if verts_raw.len() > ctx.limits.max_vertices {
        return Err(LottieError::VertexLimitExceeded { max: ctx.limits.max_vertices });
    }
    if verts_raw.is_empty() {
        return Ok(None);
    }
    ctx.count_vertices(verts_raw.len())?;
    let closed = field_bool(obj, "c");
    let ins_raw = field_array(obj, "i").unwrap_or(&[]);
    let outs_raw = field_array(obj, "o").unwrap_or(&[]);

    let mut verts: Vec<[f32; 2]> = Vec::with_capacity(verts_raw.len());
    let mut ins: Vec<[f32; 2]> = Vec::with_capacity(verts_raw.len());
    let mut outs: Vec<[f32; 2]> = Vec::with_capacity(verts_raw.len());
    for idx in 0..verts_raw.len() {
        let Some(v) = parse_vec2(&verts_raw[idx]) else {
            return Ok(None);
        };
        let ti = ins_raw.get(idx).and_then(parse_vec2).unwrap_or([0.0, 0.0]);
        let to = outs_raw.get(idx).and_then(parse_vec2).unwrap_or([0.0, 0.0]);
        verts.push(v);
        ins.push(ti);
        outs.push(to);
    }

    if reverse && verts.len() > 1 {
        verts.reverse();
        ins.reverse();
        outs.reverse();
        std::mem::swap(&mut ins, &mut outs);
    }
    Ok(Some(RawBezier { verts, ins, outs, closed }))
}

#[inline]
fn eval_cubic_pt(p0: [f32; 2], c1: [f32; 2], c2: [f32; 2], p1: [f32; 2], u: f32) -> [f32; 2] {
    let inv = 1.0 - u;
    let (b0, b1, b2, b3) = (inv * inv * inv, 3.0 * inv * inv * u, 3.0 * inv * u * u, u * u * u);
    [
        b0 * p0[0] + b1 * c1[0] + b2 * c2[0] + b3 * p1[0],
        b0 * p0[1] + b1 * c1[1] + b2 * c2[1] + b3 * p1[1],
    ]
}

/// Adaptively flattens a [`RawBezier`] into a Rune [`Path`], honoring `ctx.flatten_scale` without
/// inserting near-corner sliver vertices (exact miter-limit angles use `CornerTangents` instead).
pub(super) fn flatten_raw_bezier(
    raw: &RawBezier,
    ctx: &mut LowerCtx<'_>,
) -> Result<Path, LottieError> {
    let n = raw.verts.len();
    let seg_count = raw.seg_count();
    let sc = ctx.flatten_scale.clamp(1.0, 256.0);
    let mut path = Path::new().move_to(raw.verts[0]);
    for idx in 0..seg_count {
        let next = (idx + 1) % n;
        let p0 = raw.verts[idx];
        let p1 = raw.verts[next];
        if raw.seg_is_line(idx) {
            path = path.line_to(p1);
            continue;
        }
        let c1 = [p0[0] + raw.outs[idx][0], p0[1] + raw.outs[idx][1]];
        let c2 = [p1[0] + raw.ins[next][0], p1[1] + raw.ins[next][1]];
        let before = path.subpaths.last().map_or(0, |s| s.points.len());
        if sc <= 1.01 {
            path = path.cubic_to(c1, c2, p1);
        } else {
            let steps = raw.seg_steps(idx, sc);
            for k in 1..steps {
                let u = k as f32 / steps as f32;
                path = path.line_to(eval_cubic_pt(p0, c1, c2, p1, u));
            }
            path = path.line_to(p1);
        }
        let after = path.subpaths.last().map_or(0, |s| s.points.len());
        let extra = after.saturating_sub(before).saturating_sub(1);
        if extra > 0 {
            ctx.count_vertices(extra)?;
        }
    }
    if raw.closed {
        path = path.close();
    }
    Ok(path)
}

/// Flattens a [`RawBezier`] using fixed per-segment uniform parameter steps so linear vertex
/// blending between keyframes matches exact Bézier control-point interpolation.
pub(super) fn flatten_raw_bezier_uniform(
    raw: &RawBezier,
    steps: &[usize],
    ctx: &mut LowerCtx<'_>,
) -> Result<Path, LottieError> {
    let n = raw.verts.len();
    let seg_count = raw.seg_count();
    let total_extra: usize = steps.iter().map(|&s| s.saturating_sub(1)).sum();
    if total_extra > 0 {
        ctx.count_vertices(total_extra)?;
    }
    let mut points = Vec::with_capacity(n + total_extra);
    points.push(raw.verts[0]);
    for (idx, &st) in steps.iter().enumerate().take(seg_count) {
        let next = (idx + 1) % n;
        let (p0, p1) = (raw.verts[idx], raw.verts[next]);
        let c1 = [p0[0] + raw.outs[idx][0], p0[1] + raw.outs[idx][1]];
        let c2 = [p1[0] + raw.ins[next][0], p1[1] + raw.ins[next][1]];
        let st = st.max(1);
        let is_closing_seg = raw.closed && idx + 1 == seg_count;
        let last_k = if is_closing_seg { st - 1 } else { st };
        for k in 1..=last_k {
            if k == st {
                points.push(p1);
            } else {
                let u = k as f32 / st as f32;
                let inv = 1.0 - u;
                let (b0, b1, b2, b3) = (
                    inv * inv * inv,
                    3.0 * inv * inv * u,
                    3.0 * inv * u * u,
                    u * u * u,
                );
                points.push([
                    b0 * p0[0] + b1 * c1[0] + b2 * c2[0] + b3 * p1[0],
                    b0 * p0[1] + b1 * c1[1] + b2 * c2[1] + b3 * p1[1],
                ]);
            }
        }
    }
    Ok(Path { subpaths: vec![rune_shape::Subpath { points, closed: raw.closed }] })
}
