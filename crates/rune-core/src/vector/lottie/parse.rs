//! Bounded JSON streaming deserialization and low-level Bodymovin value helpers.

use std::fmt;

use serde::de::{self, DeserializeSeed, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Number, Value};

use crate::color::{Color, hex as parse_hex_str, srgb_decode};
use crate::shape::Path;

use super::anim::LowerCtx;
use super::limits::{LottieError, LottieLimits};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BudgetBreach {
    Depth,
    Values,
}

struct ParseCounter {
    values: usize,
    breach: Option<BudgetBreach>,
}

struct BoundedSeed<'a> {
    depth: usize,
    max_depth: usize,
    max_values: usize,
    counter: &'a mut ParseCounter,
}

impl<'de> DeserializeSeed<'de> for BoundedSeed<'_> {
    type Value = Value;

    fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        if self.counter.values >= self.max_values {
            self.counter.breach = Some(BudgetBreach::Values);
            return Err(de::Error::custom("json value limit exceeded"));
        }
        self.counter.values += 1;
        deserializer.deserialize_any(BoundedVisitor {
            depth: self.depth,
            max_depth: self.max_depth,
            max_values: self.max_values,
            counter: self.counter,
        })
    }
}

struct BoundedVisitor<'a> {
    depth: usize,
    max_depth: usize,
    max_values: usize,
    counter: &'a mut ParseCounter,
}

impl<'de> Visitor<'de> for BoundedVisitor<'_> {
    type Value = Value;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any valid JSON value")
    }

    fn visit_bool<E: de::Error>(self, v: bool) -> Result<Value, E> {
        Ok(Value::Bool(v))
    }

    fn visit_i64<E: de::Error>(self, v: i64) -> Result<Value, E> {
        Ok(Value::Number(Number::from(v)))
    }

    fn visit_u64<E: de::Error>(self, v: u64) -> Result<Value, E> {
        Ok(Value::Number(Number::from(v)))
    }

    fn visit_f64<E: de::Error>(self, v: f64) -> Result<Value, E> {
        Ok(Number::from_f64(v).map(Value::Number).unwrap_or(Value::Null))
    }

    fn visit_str<E: de::Error>(self, v: &str) -> Result<Value, E> {
        Ok(Value::String(v.to_owned()))
    }

    fn visit_string<E: de::Error>(self, v: String) -> Result<Value, E> {
        Ok(Value::String(v))
    }

    fn visit_none<E: de::Error>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_unit<E: de::Error>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        if self.depth >= self.max_depth {
            self.counter.breach = Some(BudgetBreach::Depth);
            return Err(de::Error::custom("json depth limit exceeded"));
        }
        let mut out = Vec::new();
        while let Some(elem) = seq.next_element_seed(BoundedSeed {
            depth: self.depth + 1,
            max_depth: self.max_depth,
            max_values: self.max_values,
            counter: &mut *self.counter,
        })? {
            out.push(elem);
        }
        Ok(Value::Array(out))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        if self.depth >= self.max_depth {
            self.counter.breach = Some(BudgetBreach::Depth);
            return Err(de::Error::custom("json depth limit exceeded"));
        }
        let mut out = Map::new();
        while let Some(key) = map.next_key::<String>()? {
            let val = map.next_value_seed(BoundedSeed {
                depth: self.depth + 1,
                max_depth: self.max_depth,
                max_values: self.max_values,
                counter: &mut *self.counter,
            })?;
            out.insert(key, val);
        }
        Ok(Value::Object(out))
    }
}

/// Parses UTF-8 JSON bytes into a [`serde_json::Value`] while strictly enforcing byte size,
/// container nesting depth, and total value count during streaming deserialization.
pub(super) fn parse_bounded_json(
    bytes: &[u8],
    limits: &LottieLimits,
) -> Result<Value, LottieError> {
    if bytes.len() > limits.max_bytes {
        return Err(LottieError::InputTooLarge { bytes: bytes.len(), max: limits.max_bytes });
    }
    let mut counter = ParseCounter { values: 0, breach: None };
    let mut de = serde_json::Deserializer::from_slice(bytes);
    let seed = BoundedSeed {
        depth: 0,
        max_depth: limits.max_json_depth,
        max_values: limits.max_json_values,
        counter: &mut counter,
    };
    let parsed = seed.deserialize(&mut de);
    if let Some(breach) = counter.breach {
        return Err(match breach {
            BudgetBreach::Depth => LottieError::JsonDepthExceeded { max: limits.max_json_depth },
            BudgetBreach::Values => {
                LottieError::JsonNodeLimitExceeded { max: limits.max_json_values }
            }
        });
    }
    let value = parsed.map_err(|e| LottieError::InvalidJson(e.to_string()))?;
    de.end().map_err(|e| LottieError::InvalidJson(e.to_string()))?;
    Ok(value)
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
pub(super) fn field_f64(obj: &Map<String, Value>, key: &str) -> Option<f64> {
    obj.get(key).and_then(val_f64)
}

#[inline]
pub(super) fn field_f32(obj: &Map<String, Value>, key: &str) -> Option<f32> {
    obj.get(key).and_then(val_f32)
}

#[inline]
pub(super) fn field_i64(obj: &Map<String, Value>, key: &str) -> Option<i64> {
    obj.get(key).and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)))
}

#[inline]
pub(super) fn field_str<'a>(obj: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    obj.get(key).and_then(Value::as_str)
}

#[inline]
pub(super) fn field_bool(obj: &Map<String, Value>, key: &str) -> bool {
    match obj.get(key) {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_i64().is_some_and(|i| i != 0),
        _ => false,
    }
}

#[inline]
pub(super) fn field_array<'a>(obj: &'a Map<String, Value>, key: &str) -> Option<&'a [Value]> {
    obj.get(key).and_then(Value::as_array).map(Vec::as_slice)
}

#[inline]
pub(super) fn field_obj<'a>(
    obj: &'a Map<String, Value>,
    key: &str,
) -> Option<&'a Map<String, Value>> {
    obj.get(key).and_then(Value::as_object)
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
        Value::Object(m) => m,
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
