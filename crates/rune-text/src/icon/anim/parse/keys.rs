//! Keyframe values, key times, key splines and SMIL clock values, each bounded before use.

use super::*;
use super::scan::{parse_finite, parse_small_numbers};

pub(super) fn uniform_key_times(count: usize, mode: CalcMode) -> Box<[f32]> {
    if mode == CalcMode::Discrete {
        (0..count).map(|i| i as f32 / count as f32).collect()
    } else {
        let denom = (count - 1).max(1) as f32;
        (0..count).map(|i| i as f32 / denom).collect()
    }
}

pub(super) fn paced_key_times(values: &TrackValues) -> Box<[f32]> {
    let n = values.len();
    let mut dists = Vec::with_capacity(n);
    dists.push(0.0f32);
    let mut total = 0.0f32;
    match values {
        TrackValues::Scalar(vals) => {
            for pair in vals.windows(2) {
                let (a, b) = (pair[0], pair[1]);
                let len = a.len.max(b.len) as usize;
                let sq: f32 = (0..len).map(|i| { let d = b.v[i] - a.v[i]; d * d }).sum();
                total += sq.sqrt();
                dists.push(total);
            }
        }
        TrackValues::Dash(vals) => {
            for pair in vals.windows(2) {
                total += dash::dash_distance(pair[0], pair[1]);
                dists.push(total);
            }
        }
    }
    if total <= 1e-6 || !total.is_finite() {
        return uniform_key_times(n, CalcMode::Linear);
    }
    dists.iter().map(|&d| (d / total).clamp(0.0, 1.0)).collect()
}

pub(super) fn parse_key_val(raw: &str, attr: AttrKind, is_delta: bool, vb_diag: f32) -> Option<KeyVal> {
    if attr == AttrKind::StrokeDashoffset {
        let v = dash::parse_dash_len(raw, vb_diag, true)?;
        return Some(KeyVal::scalar(v));
    }
    let nums = parse_small_numbers::<3>(raw)?;
    if nums.is_empty() {
        return None;
    }
    let mut v = [0.0f32; 3];
    for (i, &n) in nums.iter().enumerate() {
        v[i] = n;
    }
    let mut len = nums.len() as u8;
    // Normalize 1-arg `scale(s)` to `scale(s, s)` at compile time so mixed 1-arg / 2-arg scale
    // animations interpolate `sy` smoothly instead of interpolating from 0.
    if matches!(attr, AttrKind::Transform(TransformKind::Scale)) && len == 1 {
        v[1] = v[0];
        len = 2;
    }
    Some(clamp_key_val(KeyVal { v, len }, attr, is_delta))
}

pub(super) fn clamp_key_val(mut kv: KeyVal, attr: AttrKind, is_delta: bool) -> KeyVal {
    match attr {
        AttrKind::Opacity | AttrKind::FillOpacity | AttrKind::StrokeOpacity => {
            kv.v[0] = if is_delta { kv.v[0].clamp(-1.0, 1.0) } else { kv.v[0].clamp(0.0, 1.0) };
        }
        AttrKind::StrokeWidth => {
            kv.v[0] = if is_delta { kv.v[0].clamp(-MAX_STROKE_WIDTH, MAX_STROKE_WIDTH) } else { kv.v[0].clamp(0.0, MAX_STROKE_WIDTH) };
        }
        AttrKind::StrokeDashoffset => {
            kv.v[0] = kv.v[0].clamp(-MAX_DASH_VAL, MAX_DASH_VAL);
        }
        AttrKind::StrokeDasharray => {}
        AttrKind::R | AttrKind::Rx | AttrKind::Ry | AttrKind::Width | AttrKind::Height => {
            kv.v[0] = if is_delta { kv.v[0].clamp(-MAX_COORD, MAX_COORD) } else { kv.v[0].clamp(0.0, MAX_COORD) };
        }
        AttrKind::Cx | AttrKind::Cy | AttrKind::X | AttrKind::Y | AttrKind::X1 | AttrKind::Y1 | AttrKind::X2 | AttrKind::Y2 => {
            kv.v[0] = kv.v[0].clamp(-MAX_COORD, MAX_COORD);
        }
        AttrKind::Transform(TransformKind::Scale) => {
            kv.v[0] = kv.v[0].clamp(-MAX_SCALE, MAX_SCALE);
            kv.v[1] = kv.v[1].clamp(-MAX_SCALE, MAX_SCALE);
        }
        AttrKind::Transform(TransformKind::Translate) => {
            kv.v[0] = kv.v[0].clamp(-MAX_COORD, MAX_COORD);
            kv.v[1] = kv.v[1].clamp(-MAX_COORD, MAX_COORD);
        }
        AttrKind::Transform(TransformKind::Rotate) => {
            kv.v[0] = kv.v[0].clamp(-36_000.0, 36_000.0);
            kv.v[1] = kv.v[1].clamp(-MAX_COORD, MAX_COORD);
            kv.v[2] = kv.v[2].clamp(-MAX_COORD, MAX_COORD);
        }
        AttrKind::Transform(TransformKind::SkewX | TransformKind::SkewY) => {
            kv.v[0] = kv.v[0].clamp(-MAX_SKEW_DEG, MAX_SKEW_DEG);
        }
    }
    kv
}

pub(super) fn parse_key_times(raw: &str, count: usize, mode: CalcMode) -> Option<Box<[f32]>> {
    let mut parsed = Vec::with_capacity(count);
    let mut raw_parts = 0usize;
    for part in raw.split(';') {
        raw_parts += 1;
        if raw_parts > count + 1 {
            return None;
        }
        let t = part.trim();
        if t.is_empty() {
            continue;
        }
        if parsed.len() >= count {
            return None;
        }
        let v = parse_finite(t)?;
        if !(0.0..=1.0).contains(&v) {
            return None;
        }
        if let Some(&prev) = parsed.last()
            && v < prev
        {
            return None;
        }
        parsed.push(v);
    }
    if parsed.len() != count || parsed[0] != 0.0 {
        return None;
    }
    if mode != CalcMode::Discrete && (parsed[count - 1] - 1.0).abs() > 1e-4 {
        return None;
    }
    Some(parsed.into_boxed_slice())
}

pub(super) fn parse_key_splines(raw: &str, segments: usize) -> Option<Box<[[f32; 4]]>> {
    let mut out = Vec::with_capacity(segments);
    let mut raw_parts = 0usize;
    for part in raw.split(';') {
        raw_parts += 1;
        if raw_parts > segments + 1 {
            return None;
        }
        let t = part.trim();
        if t.is_empty() {
            continue;
        }
        if out.len() >= segments {
            return None;
        }
        let nums = parse_small_numbers::<4>(t)?;
        if nums.len() != 4 || !(0.0..=1.0).contains(&nums[0]) || !(0.0..=1.0).contains(&nums[2]) {
            return None;
        }
        out.push([
            nums[0],
            nums[1].clamp(MIN_SPLINE_Y, MAX_SPLINE_Y),
            nums[2],
            nums[3].clamp(MIN_SPLINE_Y, MAX_SPLINE_Y),
        ]);
    }
    if out.len() != segments {
        return None;
    }
    Some(out.into_boxed_slice())
}

/// Parses SMIL clock values: `hh:mm:ss(.fff)`, `mm:ss(.fff)`, `h`, `min`, `s`, `ms`, or bare
/// seconds, with optional leading `+` or `-`.
pub(super) fn parse_clock(raw: &str) -> Option<f32> {
    let t = raw.trim();
    if t.is_empty() {
        return None;
    }
    let (sign, body) = if let Some(rest) = t.strip_prefix('-') {
        (-1.0f32, rest.trim())
    } else if let Some(rest) = t.strip_prefix('+') {
        (1.0f32, rest.trim())
    } else {
        (1.0f32, t)
    };
    if body.starts_with(['+', '-']) {
        return None;
    }
    let mag = if body.contains(':') {
        let mut parts = body.split(':');
        let a = parts.next()?;
        let b = parts.next()?;
        let c = parts.next();
        if parts.next().is_some() {
            return None;
        }
        match c {
            Some(sec) => {
                let h = parse_finite(a)?;
                let m = parse_finite(b)?;
                let s = parse_finite(sec)?;
                if h < 0.0 || !(0.0..60.0).contains(&m) || !(0.0..60.0).contains(&s) {
                    return None;
                }
                h * 3600.0 + m * 60.0 + s
            }
            None => {
                let m = parse_finite(a)?;
                let s = parse_finite(b)?;
                if m < 0.0 || !(0.0..60.0).contains(&s) {
                    return None;
                }
                m * 60.0 + s
            }
        }
    } else if let Some(v) = body.strip_suffix("ms") {
        parse_finite(v)? / 1000.0
    } else if let Some(v) = body.strip_suffix("min") {
        parse_finite(v)? * 60.0
    } else if let Some(v) = body.strip_suffix('h') {
        parse_finite(v)? * 3600.0
    } else if let Some(v) = body.strip_suffix('s') {
        parse_finite(v)?
    } else {
        parse_finite(body)?
    };
    let val = sign * mag;
    val.is_finite().then_some(val)
}
