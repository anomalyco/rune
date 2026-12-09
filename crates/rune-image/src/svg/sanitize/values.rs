#![forbid(unsafe_code)]
//! Presentation, style, paint, path, transform, and numeric value validators for
//! [`super::sanitize_svg`].

use super::{PRESENTATION_ATTRS, SvgDiagnostic, SvgDiagnosticKind, SvgLimits};

const MAX_STYLE_DECLARATIONS: usize = 32;
/// Upper bound on combined linear scale (column and row norms) across chained and nested transforms.
const MAX_COMBINED_SCALE: f64 = 256.0;
pub(super) const IDENTITY_CTM: [f64; 6] = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

fn mul_affine(p: [f64; 6], c: [f64; 6]) -> [f64; 6] {
    [
        p[0] * c[0] + p[2] * c[1],
        p[1] * c[0] + p[3] * c[1],
        p[0] * c[2] + p[2] * c[3],
        p[1] * c[2] + p[3] * c[3],
        p[0] * c[4] + p[2] * c[5] + p[4],
        p[1] * c[4] + p[3] * c[5] + p[5],
    ]
}

fn check_ctm(tag: &str, m: [f64; 6], limits: &SvgLimits) -> Result<(), SvgDiagnostic> {
    let max_tx = f64::from(limits.max_coord) * 4.0;
    let finite = m.iter().all(|v| v.is_finite());
    let scale_ok = m[0].hypot(m[1]) <= MAX_COMBINED_SCALE
        && m[2].hypot(m[3]) <= MAX_COMBINED_SCALE
        && m[0].hypot(m[2]) <= MAX_COMBINED_SCALE
        && m[1].hypot(m[3]) <= MAX_COMBINED_SCALE;
    if !finite || !scale_ok || m[4].abs() > max_tx || m[5].abs() > max_tx {
        return Err(SvgDiagnostic::on_attr(
            SvgDiagnosticKind::LimitExceeded,
            tag,
            "transform",
            format!("combined transform exceeds safe scale/translation bounds on <{tag}>"),
        ));
    }
    Ok(())
}

fn op_affine(op: &str, nums: &[f32]) -> [f64; 6] {
    let f = |i: usize| f64::from(nums[i]);
    match op {
        "matrix" => [f(0), f(1), f(2), f(3), f(4), f(5)],
        "translate" => [
            1.0,
            0.0,
            0.0,
            1.0,
            f(0),
            nums.get(1).map_or(0.0, |&v| f64::from(v)),
        ],
        "scale" => [
            f(0),
            0.0,
            0.0,
            nums.get(1).map_or_else(|| f(0), |&v| f64::from(v)),
            0.0,
            0.0,
        ],
        "rotate" => {
            let (sin, cos) = f(0).to_radians().sin_cos();
            let (cx, cy) = if nums.len() == 3 {
                (f(1), f(2))
            } else {
                (0.0, 0.0)
            };
            [
                cos,
                sin,
                -sin,
                cos,
                cx - cos * cx + sin * cy,
                cy - sin * cx - cos * cy,
            ]
        }
        "skewX" => [1.0, 0.0, f(0).to_radians().tan(), 1.0, 0.0, 0.0],
        "skewY" => [1.0, f(0).to_radians().tan(), 0.0, 1.0, 0.0, 0.0],
        _ => IDENTITY_CTM,
    }
}

pub(super) enum Pres {
    Unknown,
    Drop,
    Emit(&'static str, String),
}

/// Upserts `key` into `out` in place so canonical output never contains duplicate XML
/// attributes and later/higher-precedence declarations overwrite earlier ones.
pub(super) fn set_attr(out: &mut Vec<(&'static str, String)>, key: &'static str, val: String) {
    if let Some((_, existing)) = out.iter_mut().find(|(k, _)| *k == key) {
        *existing = val;
    } else {
        out.push((key, val));
    }
}

pub(super) fn validate_presentation(
    tag: &str,
    name: &str,
    val: &str,
    limits: &SvgLimits,
) -> Result<Pres, SvgDiagnostic> {
    let Some(&canon) = PRESENTATION_ATTRS.iter().find(|&&k| k == name) else {
        return Ok(Pres::Unknown);
    };
    let v = match canon {
        "fill" | "stroke" | "color" => validate_paint(tag, canon, val)?,
        "stroke-width" => fmt_num(parse_length(tag, canon, val, 0.0, limits.max_stroke_width)?),
        "stroke-miterlimit" => fmt_num(parse_length(tag, canon, val, 1.0, 100.0)?),
        "stroke-linecap" => match val.trim() {
            "butt" | "round" | "square" => val.trim().to_owned(),
            _ => {
                return Err(SvgDiagnostic::on_attr(
                    SvgDiagnosticKind::InvalidValue,
                    tag,
                    canon,
                    format!("invalid stroke-linecap {val:?} on <{tag}>"),
                ));
            }
        },
        "stroke-linejoin" => match val.trim() {
            "miter" | "round" | "bevel" => val.trim().to_owned(),
            _ => {
                return Err(SvgDiagnostic::on_attr(
                    SvgDiagnosticKind::InvalidValue,
                    tag,
                    canon,
                    format!("invalid stroke-linejoin {val:?} on <{tag}>"),
                ));
            }
        },
        "stroke-dasharray" => validate_dasharray(tag, val, limits)?,
        "stroke-dashoffset" => fmt_num(parse_length(tag, canon, val, -1024.0, 1024.0)?),
        "fill-rule" | "clip-rule" => match val.trim() {
            "nonzero" | "evenodd" => val.trim().to_owned(),
            _ => {
                return Err(SvgDiagnostic::on_attr(
                    SvgDiagnosticKind::InvalidValue,
                    tag,
                    canon,
                    format!("invalid {canon} {val:?} on <{tag}>"),
                ));
            }
        },
        "opacity" | "fill-opacity" | "stroke-opacity" => fmt_num(parse_opacity(tag, canon, val)?),
        "paint-order" => validate_paint_order(tag, val)?,
        "shape-rendering" => match val.trim() {
            "auto" | "optimizeSpeed" | "crispEdges" | "geometricPrecision" => val.trim().to_owned(),
            _ => {
                return Err(SvgDiagnostic::on_attr(
                    SvgDiagnosticKind::InvalidValue,
                    tag,
                    canon,
                    format!("invalid shape-rendering {val:?} on <{tag}>"),
                ));
            }
        },
        "vector-effect" => match val.trim() {
            "none" | "non-scaling-stroke" => val.trim().to_owned(),
            _ => {
                return Err(SvgDiagnostic::on_attr(
                    SvgDiagnosticKind::InvalidValue,
                    tag,
                    canon,
                    format!("invalid vector-effect {val:?} on <{tag}>"),
                ));
            }
        },
        "visibility" => match val.trim() {
            "visible" | "hidden" | "collapse" => val.trim().to_owned(),
            _ => {
                return Err(SvgDiagnostic::on_attr(
                    SvgDiagnosticKind::InvalidValue,
                    tag,
                    canon,
                    format!("invalid visibility {val:?} on <{tag}>"),
                ));
            }
        },
        "display" => match val.trim() {
            "none" => "none".to_owned(),
            "inline" | "block" | "initial" => return Ok(Pres::Drop),
            _ => {
                return Err(SvgDiagnostic::on_attr(
                    SvgDiagnosticKind::InvalidValue,
                    tag,
                    canon,
                    format!("invalid display {val:?} on <{tag}>"),
                ));
            }
        },
        _ => return Ok(Pres::Unknown),
    };
    Ok(Pres::Emit(canon, v))
}

pub(super) fn validate_safe_style(
    tag: &str,
    style: &str,
    out: &mut Vec<(&'static str, String)>,
    limits: &SvgLimits,
) -> Result<(), SvgDiagnostic> {
    if style.contains('\\') || style.contains("/*") {
        return Err(SvgDiagnostic::on_attr(
            SvgDiagnosticKind::DisallowedCssProperty,
            tag,
            "style",
            format!("disallowed CSS escape or comment in style on <{tag}>"),
        ));
    }
    let mut count = 0usize;
    for decl in style.split(';') {
        let decl = decl.trim();
        if decl.is_empty() {
            continue;
        }
        count += 1;
        if count > MAX_STYLE_DECLARATIONS {
            return Err(SvgDiagnostic::on_attr(
                SvgDiagnosticKind::LimitExceeded,
                tag,
                "style",
                format!("style exceeds {MAX_STYLE_DECLARATIONS} declarations on <{tag}>"),
            ));
        }
        let Some((prop, val)) = decl.split_once(':') else {
            return Err(SvgDiagnostic::on_attr(
                SvgDiagnosticKind::InvalidValue,
                tag,
                "style",
                format!("malformed style declaration {decl:?} on <{tag}>"),
            ));
        };
        let prop = prop.trim();
        let val = val.trim();
        if prop == "color" && is_safe_css_var(val) {
            continue;
        }
        if tag == "svg"
            && prop == "overflow"
            && matches!(val, "visible" | "hidden" | "auto" | "scroll")
        {
            continue;
        }
        match validate_presentation(tag, prop, val, limits)? {
            Pres::Emit(k, v) => set_attr(out, k, v),
            Pres::Drop => out.retain(|(existing, _)| *existing != prop),
            Pres::Unknown => {
                return Err(SvgDiagnostic::on_attr(
                    SvgDiagnosticKind::DisallowedCssProperty,
                    tag,
                    prop,
                    format!("disallowed CSS property {prop:?} in style on <{tag}>"),
                ));
            }
        }
    }
    Ok(())
}

fn is_safe_css_var(val: &str) -> bool {
    let Some(inner) = val.strip_prefix("var(--").and_then(|s| s.strip_suffix(')')) else {
        return false;
    };
    !inner.is_empty()
        && inner.len() <= 64
        && inner
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn validate_paint(tag: &str, attr: &str, raw: &str) -> Result<String, SvgDiagnostic> {
    let t = raw.trim();
    match t {
        "none" | "currentColor" | "inherit" => Ok(t.to_owned()),
        "transparent" => Ok("none".to_owned()),
        "black" => Ok("#000000".to_owned()),
        "white" => Ok("#ffffff".to_owned()),
        _ if t.starts_with('#') => {
            let hex = &t[1..];
            if matches!(hex.len(), 3 | 4 | 6 | 8) && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                Ok(t.to_owned())
            } else {
                Err(SvgDiagnostic::on_attr(
                    SvgDiagnosticKind::InvalidValue,
                    tag,
                    attr,
                    format!("invalid hex color {t:?} in {attr} on <{tag}>"),
                ))
            }
        }
        _ if t.starts_with("rgb(") && t.ends_with(')') => {
            parse_rgb_hex(tag, attr, &t[4..t.len() - 1], false)
        }
        _ if t.starts_with("rgba(") && t.ends_with(')') => {
            parse_rgb_hex(tag, attr, &t[5..t.len() - 1], true)
        }
        _ => Err(SvgDiagnostic::on_attr(
            SvgDiagnosticKind::InvalidValue,
            tag,
            attr,
            format!("disallowed paint value {t:?} in {attr} on <{tag}>"),
        )),
    }
}

fn parse_rgb_hex(
    tag: &str,
    attr: &str,
    args: &str,
    with_alpha: bool,
) -> Result<String, SvgDiagnostic> {
    let nums = parse_numbers(tag, attr, args, 4)?;
    let want = if with_alpha { 4 } else { 3 };
    if nums.len() != want {
        return Err(SvgDiagnostic::on_attr(
            SvgDiagnosticKind::InvalidValue,
            tag,
            attr,
            format!("invalid rgb/rgba color in {attr} on <{tag}>"),
        ));
    }
    let ch = |v: f32| -> Result<u8, SvgDiagnostic> {
        if !(0.0..=255.0).contains(&v) {
            return Err(SvgDiagnostic::on_attr(
                SvgDiagnosticKind::InvalidValue,
                tag,
                attr,
                format!("rgb channel {v} out of [0, 255] in {attr} on <{tag}>"),
            ));
        }
        Ok(v.round() as u8)
    };
    let (r, g, b) = (ch(nums[0])?, ch(nums[1])?, ch(nums[2])?);
    if with_alpha {
        if !(0.0..=1.0).contains(&nums[3]) {
            return Err(SvgDiagnostic::on_attr(
                SvgDiagnosticKind::InvalidValue,
                tag,
                attr,
                format!("rgba alpha out of [0, 1] in {attr} on <{tag}>"),
            ));
        }
        let a = (nums[3] * 255.0).round() as u8;
        Ok(format!("#{r:02x}{g:02x}{b:02x}{a:02x}"))
    } else {
        Ok(format!("#{r:02x}{g:02x}{b:02x}"))
    }
}

pub(super) fn validate_dasharray(
    tag: &str,
    raw: &str,
    limits: &SvgLimits,
) -> Result<String, SvgDiagnostic> {
    let t = raw.trim();
    if t == "none" {
        return Ok("none".to_owned());
    }
    let mut vals = Vec::new();
    let mut sum = 0.0f32;
    for part in t
        .split(|c: char| c == ',' || c.is_ascii_whitespace())
        .filter(|s| !s.is_empty())
    {
        if vals.len() >= limits.max_dash_entries {
            return Err(SvgDiagnostic::on_attr(
                SvgDiagnosticKind::LimitExceeded,
                tag,
                "stroke-dasharray",
                format!(
                    "stroke-dasharray exceeds {} entries on <{tag}>",
                    limits.max_dash_entries
                ),
            ));
        }
        let v = parse_length(tag, "stroke-dasharray", part, 0.0, 1024.0)?;
        sum += v;
        vals.push(fmt_num(v));
    }
    if vals.is_empty() || sum < limits.min_dash_sum {
        return Err(SvgDiagnostic::on_attr(
            SvgDiagnosticKind::InvalidValue,
            tag,
            "stroke-dasharray",
            format!("stroke-dasharray {raw:?} invalid or too fine on <{tag}>"),
        ));
    }
    Ok(vals.join(" "))
}

fn validate_paint_order(tag: &str, raw: &str) -> Result<String, SvgDiagnostic> {
    let t = raw.trim();
    if t == "normal" {
        return Ok("normal".to_owned());
    }
    let mut kept: Vec<&str> = Vec::new();
    for tok in t.split_ascii_whitespace() {
        if !matches!(tok, "fill" | "stroke" | "markers") || kept.contains(&tok) {
            return Err(SvgDiagnostic::on_attr(
                SvgDiagnosticKind::InvalidValue,
                tag,
                "paint-order",
                format!("invalid paint-order {raw:?} on <{tag}>"),
            ));
        }
        kept.push(tok);
    }
    if kept.is_empty() {
        return Err(SvgDiagnostic::on_attr(
            SvgDiagnosticKind::InvalidValue,
            tag,
            "paint-order",
            format!("empty paint-order on <{tag}>"),
        ));
    }
    Ok(kept.join(" "))
}

pub(super) fn validate_preserve_aspect_ratio(raw: &str) -> Result<(), SvgDiagnostic> {
    let parts: Vec<&str> = raw.split_ascii_whitespace().collect();
    if parts.is_empty() || parts.len() > 2 {
        return Err(SvgDiagnostic::on_attr(
            SvgDiagnosticKind::InvalidValue,
            "svg",
            "preserveAspectRatio",
            format!("invalid preserveAspectRatio {raw:?} on <svg>"),
        ));
    }
    if parts[0] == "none" {
        return if parts.len() == 1 {
            Ok(())
        } else {
            Err(SvgDiagnostic::on_attr(
                SvgDiagnosticKind::InvalidValue,
                "svg",
                "preserveAspectRatio",
                format!("invalid preserveAspectRatio {raw:?} on <svg>"),
            ))
        };
    }
    let align_ok = matches!(
        parts[0],
        "xMinYMin"
            | "xMidYMin"
            | "xMaxYMin"
            | "xMinYMid"
            | "xMidYMid"
            | "xMaxYMid"
            | "xMinYMax"
            | "xMidYMax"
            | "xMaxYMax"
    );
    let meet_ok = parts.get(1).is_none_or(|&m| matches!(m, "meet" | "slice"));
    if align_ok && meet_ok {
        Ok(())
    } else {
        Err(SvgDiagnostic::on_attr(
            SvgDiagnosticKind::InvalidValue,
            "svg",
            "preserveAspectRatio",
            format!("invalid preserveAspectRatio {raw:?} on <svg>"),
        ))
    }
}

pub(super) fn parse_root_dim(
    attr: &str,
    raw: &str,
    limits: &SvgLimits,
) -> Result<Option<f32>, SvgDiagnostic> {
    let t = raw.trim();
    if let Some(pct) = t.strip_suffix('%') {
        let p = parse_finite("svg", attr, pct)?;
        if !(0.0..=1000.0).contains(&p) || p == 0.0 {
            return Err(SvgDiagnostic::on_attr(
                SvgDiagnosticKind::LimitExceeded,
                "svg",
                attr,
                format!("{attr} percentage {raw:?} out of bounds on <svg>"),
            ));
        }
        return Ok(None);
    }
    parse_length("svg", attr, t, limits.min_view_dim, limits.max_view_dim).map(Some)
}

pub(super) fn validate_points(
    tag: &str,
    raw: &str,
    limits: &SvgLimits,
) -> Result<String, SvgDiagnostic> {
    if raw.len() > limits.max_path_bytes {
        return Err(SvgDiagnostic::on_attr(
            SvgDiagnosticKind::LimitExceeded,
            tag,
            "points",
            format!("<{tag}> points exceed {} byte limit", limits.max_path_bytes),
        ));
    }
    let nums = parse_numbers(tag, "points", raw, limits.max_points_numbers)?;
    if nums.len() < 4 || !nums.len().is_multiple_of(2) {
        return Err(SvgDiagnostic::on_attr(
            SvgDiagnosticKind::InvalidValue,
            tag,
            "points",
            format!("invalid points list on <{tag}>"),
        ));
    }
    if nums
        .iter()
        .any(|n| !(-limits.max_coord..=limits.max_coord).contains(n))
    {
        return Err(SvgDiagnostic::on_attr(
            SvgDiagnosticKind::LimitExceeded,
            tag,
            "points",
            format!("points coordinate out of bounds on <{tag}>"),
        ));
    }
    Ok(fmt_num_list(&nums))
}

pub(super) fn validate_transform(
    tag: &str,
    raw: &str,
    parent_ctm: [f64; 6],
    limits: &SvgLimits,
) -> Result<(String, [f64; 6]), SvgDiagnostic> {
    let mut ctm = parent_ctm;
    let mut ops = Vec::new();
    let mut rest = raw.trim();
    while !rest.is_empty() {
        if ops.len() >= limits.max_transform_ops {
            return Err(SvgDiagnostic::on_attr(
                SvgDiagnosticKind::LimitExceeded,
                tag,
                "transform",
                format!("too many transform operations on <{tag}>"),
            ));
        }
        let Some((name, after)) = rest.split_once('(') else {
            return Err(SvgDiagnostic::on_attr(
                SvgDiagnosticKind::InvalidValue,
                tag,
                "transform",
                format!("malformed transform {raw:?} on <{tag}>"),
            ));
        };
        let Some((args, tail)) = after.split_once(')') else {
            return Err(SvgDiagnostic::on_attr(
                SvgDiagnosticKind::InvalidValue,
                tag,
                "transform",
                format!("unclosed transform {raw:?} on <{tag}>"),
            ));
        };
        let op = name.trim().trim_start_matches(',').trim();
        let nums = parse_numbers(tag, "transform", args, 6)?;
        let valid_arity = match op {
            "matrix" => {
                nums.len() == 6
                    && nums[..4]
                        .iter()
                        .all(|v| (-limits.max_scale..=limits.max_scale).contains(v))
                    && nums[4..]
                        .iter()
                        .all(|v| (-limits.max_coord..=limits.max_coord).contains(v))
            }
            "translate" => {
                matches!(nums.len(), 1 | 2)
                    && nums
                        .iter()
                        .all(|v| (-limits.max_coord..=limits.max_coord).contains(v))
            }
            "scale" => {
                matches!(nums.len(), 1 | 2)
                    && nums
                        .iter()
                        .all(|v| (-limits.max_scale..=limits.max_scale).contains(v))
            }
            "rotate" => {
                matches!(nums.len(), 1 | 3)
                    && nums[0].abs() <= 36_000.0
                    && nums[1..]
                        .iter()
                        .all(|v| (-limits.max_coord..=limits.max_coord).contains(v))
            }
            "skewX" | "skewY" => {
                nums.len() == 1 && (-limits.max_skew_deg..=limits.max_skew_deg).contains(&nums[0])
            }
            _ => {
                return Err(SvgDiagnostic::on_attr(
                    SvgDiagnosticKind::InvalidValue,
                    tag,
                    "transform",
                    format!("disallowed transform function {op:?} on <{tag}>"),
                ));
            }
        };
        if !valid_arity {
            return Err(SvgDiagnostic::on_attr(
                SvgDiagnosticKind::InvalidValue,
                tag,
                "transform",
                format!("invalid transform {op:?} arguments on <{tag}>"),
            ));
        }
        ctm = mul_affine(ctm, op_affine(op, &nums));
        check_ctm(tag, ctm, limits)?;
        ops.push(format!("{op}({})", fmt_num_list(&nums)));
        rest = tail.trim().trim_start_matches(',').trim();
    }
    Ok((ops.join(" "), ctm))
}

pub(super) fn parse_numbers(
    tag: &str,
    attr: &str,
    s: &str,
    max: usize,
) -> Result<Vec<f32>, SvgDiagnostic> {
    let mut out = Vec::new();
    let mut start: Option<usize> = None;
    let bytes = s.as_bytes();
    let mut prev = b' ';
    for (i, &b) in bytes.iter().enumerate() {
        let sign_split = (b == b'-' || b == b'+') && !matches!(prev, b'e' | b'E');
        let sep = b == b',' || b.is_ascii_whitespace();
        if (sep || (sign_split && start.is_some()))
            && let Some(st) = start.take()
        {
            if out.len() >= max {
                return Err(SvgDiagnostic::on_attr(
                    SvgDiagnosticKind::LimitExceeded,
                    tag,
                    attr,
                    format!("too many numeric arguments in {attr} on <{tag}>"),
                ));
            }
            out.push(parse_finite(tag, attr, &s[st..i])?);
        }
        if !sep && start.is_none() {
            start = Some(i);
        }
        prev = b;
    }
    if let Some(st) = start {
        if out.len() >= max {
            return Err(SvgDiagnostic::on_attr(
                SvgDiagnosticKind::LimitExceeded,
                tag,
                attr,
                format!("too many numeric arguments in {attr} on <{tag}>"),
            ));
        }
        out.push(parse_finite(tag, attr, &s[st..])?);
    }
    Ok(out)
}

pub(super) fn parse_finite(tag: &str, attr: &str, s: &str) -> Result<f32, SvgDiagnostic> {
    let v = s.trim().parse::<f32>().map_err(|_| {
        SvgDiagnostic::on_attr(
            SvgDiagnosticKind::InvalidValue,
            tag,
            attr,
            format!("invalid number {s:?} in {attr} on <{tag}>"),
        )
    })?;
    if !v.is_finite() {
        return Err(SvgDiagnostic::on_attr(
            SvgDiagnosticKind::InvalidValue,
            tag,
            attr,
            format!("non-finite number {s:?} in {attr} on <{tag}>"),
        ));
    }
    Ok(v)
}

pub(super) fn parse_coord(
    tag: &str,
    attr: &str,
    s: &str,
    limits: &SvgLimits,
) -> Result<f32, SvgDiagnostic> {
    let v = parse_finite(tag, attr, s.trim().trim_end_matches("px"))?;
    if !(-limits.max_coord..=limits.max_coord).contains(&v) {
        return Err(SvgDiagnostic::on_attr(
            SvgDiagnosticKind::LimitExceeded,
            tag,
            attr,
            format!("{attr} coordinate {s:?} out of bounds on <{tag}>"),
        ));
    }
    Ok(v)
}

pub(super) fn parse_nonneg(
    tag: &str,
    attr: &str,
    s: &str,
    limits: &SvgLimits,
) -> Result<f32, SvgDiagnostic> {
    let v = parse_coord(tag, attr, s, limits)?;
    if v < 0.0 {
        return Err(SvgDiagnostic::on_attr(
            SvgDiagnosticKind::InvalidValue,
            tag,
            attr,
            format!("negative {attr} {s:?} on <{tag}>"),
        ));
    }
    Ok(v)
}

pub(super) fn parse_length(
    tag: &str,
    attr: &str,
    s: &str,
    min: f32,
    max: f32,
) -> Result<f32, SvgDiagnostic> {
    let v = parse_finite(tag, attr, s.trim().trim_end_matches("px"))?;
    if !(min..=max).contains(&v) {
        return Err(SvgDiagnostic::on_attr(
            SvgDiagnosticKind::LimitExceeded,
            tag,
            attr,
            format!("dimension {s:?} out of [{min}, {max}] in {attr} on <{tag}>"),
        ));
    }
    Ok(v)
}

fn parse_opacity(tag: &str, attr: &str, s: &str) -> Result<f32, SvgDiagnostic> {
    let t = s.trim();
    let v = if let Some(p) = t.strip_suffix('%') {
        parse_finite(tag, attr, p)? / 100.0
    } else {
        parse_finite(tag, attr, t)?
    };
    Ok(v.clamp(0.0, 1.0))
}

pub(super) fn parse_clock(tag: &str, attr: &str, s: &str) -> Result<f32, SvgDiagnostic> {
    let t = s.trim();
    if let Some(ms) = t.strip_suffix("ms") {
        Ok(parse_finite(tag, attr, ms)? / 1000.0)
    } else if let Some(min) = t.strip_suffix("min") {
        Ok(parse_finite(tag, attr, min)? * 60.0)
    } else if let Some(h) = t.strip_suffix('h') {
        Ok(parse_finite(tag, attr, h)? * 3600.0)
    } else if let Some(sec) = t.strip_suffix('s') {
        parse_finite(tag, attr, sec)
    } else {
        parse_finite(tag, attr, t)
    }
}

pub(super) fn fmt_num(v: f32) -> String {
    if v == 0.0 {
        "0".to_owned()
    } else if v.abs() < 1e-4 {
        format!("{v:e}")
    } else {
        format!("{v}")
    }
}

pub(super) fn fmt_num_list(nums: &[f32]) -> String {
    nums.iter()
        .map(|&n| fmt_num(n))
        .collect::<Vec<_>>()
        .join(" ")
}
