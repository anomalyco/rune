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
pub(super) fn srgb_array_to_color(arr: &[Value]) -> Option<Color> {
    let r = arr.first().and_then(val_f32)?;
    let g = arr.get(1).and_then(val_f32)?;
    let b = arr.get(2).and_then(val_f32)?;
    let a = arr.get(3).and_then(val_f32).unwrap_or(1.0);
    let max_rgb = r.max(g).max(b);
    let (nr, ng, nb, na) = if max_rgb > 1.0 {
        (
            (r / 255.0).clamp(0.0, 1.0),
            (g / 255.0).clamp(0.0, 1.0),
            (b / 255.0).clamp(0.0, 1.0),
            if a > 1.0 { (a / 255.0).clamp(0.0, 1.0) } else { a.clamp(0.0, 1.0) },
        )
    } else {
        (r.clamp(0.0, 1.0), g.clamp(0.0, 1.0), b.clamp(0.0, 1.0), a.clamp(0.0, 1.0))
    };
    Some(Color {
        r: srgb_decode(nr),
        g: srgb_decode(ng),
        b: srgb_decode(nb),
        a: na,
    })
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

/// Converts a Bodymovin Bézier shape object (`{ v, i, o, c }`) into a flattened Rune [`Path`].
pub(super) fn parse_bezier_path(
    val: &Value,
    reverse: bool,
    ctx: &mut LowerCtx<'_>,
) -> Result<Path, LottieError> {
    let obj = match val {
        Value::Object(m) => m.as_slice(),
        Value::Array(arr) => match arr.first().and_then(Value::as_object) {
            Some(m) => m,
            None => return Ok(Path::new()),
        },
        _ => return Ok(Path::new()),
    };
    let Some(verts_raw) = field_array(obj, "v") else {
        return Ok(Path::new());
    };
    if verts_raw.len() > ctx.limits.max_vertices {
        return Err(LottieError::VertexLimitExceeded { max: ctx.limits.max_vertices });
    }
    if verts_raw.is_empty() {
        return Ok(Path::new());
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
            return Ok(Path::new());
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

    let n = verts.len();
    let mut path = Path::new().move_to(verts[0]);
    let seg_count = if closed && n > 1 { n } else { n.saturating_sub(1) };
    for idx in 0..seg_count {
        let next = (idx + 1) % n;
        let p0 = verts[idx];
        let p1 = verts[next];
        let o = outs[idx];
        let i = ins[next];
        let is_line = o[0].abs() <= 1e-6
            && o[1].abs() <= 1e-6
            && i[0].abs() <= 1e-6
            && i[1].abs() <= 1e-6;
        if is_line {
            path = path.line_to(p1);
        } else {
            let c1 = [p0[0] + o[0], p0[1] + o[1]];
            let c2 = [p1[0] + i[0], p1[1] + i[1]];
            let before = path.subpaths.last().map_or(0, |s| s.points.len());
            path = path.cubic_to(c1, c2, p1);
            let after = path.subpaths.last().map_or(0, |s| s.points.len());
            let extra = after.saturating_sub(before).saturating_sub(1);
            if extra > 0 {
                ctx.count_vertices(extra)?;
            }
        }
    }
    if closed {
        path = path.close();
    }
    Ok(path)
}
