#![forbid(unsafe_code)]
//! `<animate>`, `<animateTransform>` and `<set>` attribute validators for
//! [`super::super::sanitize_svg`].

use std::borrow::Cow;

use super::super::values::{
    bad_attr, fmt_num, fmt_num_list, limit_attr, parse_clock, parse_finite, parse_numbers,
    push_fmt_num, push_fmt_num_list, validate_dasharray, validate_dasharray_into,
};
use super::super::{AnimKind, SanitizeResult, SvgDiagnostic, SvgDiagnosticKind, SvgLimits};
use super::check_forbidden_attr;

fn exact_enum(tag: &str, attr: &str, val: &str, ok: &[&str]) -> SanitizeResult<String> {
    if ok.contains(&val) {
        Ok(val.to_owned())
    } else {
        Err(bad_attr(
            tag,
            attr,
            format!("invalid {attr} {val:?} on <{tag}>"),
        ))
    }
}

fn parse_clock_attr(
    tag: &str,
    attr: &str,
    val: &str,
    min: f32,
    max: f32,
) -> SanitizeResult<String> {
    let secs = parse_clock(tag, attr, val)?;
    if !(min..=max).contains(&secs) {
        return Err(limit_attr(
            tag,
            attr,
            format!("{attr} {val:?} out of bounds on <{tag}>"),
        ));
    }
    let mut s = fmt_num(secs);
    s.push('s');
    Ok(s)
}

fn validate_keyframe_list(
    tag: &str,
    attr: &str,
    val: &str,
    limits: &SvgLimits,
    empty_err: Option<&str>,
    mut push_item: impl FnMut(&str, &mut String) -> SanitizeResult<()>,
) -> SanitizeResult<String> {
    let mut clean = String::with_capacity(val.len());
    let mut count = 0usize;
    for (raw_count, p) in val.split(';').enumerate() {
        if raw_count > limits.max_keyframes {
            return Err(limit_attr(
                tag,
                attr,
                format!("{attr} count out of bounds on <{tag}>"),
            ));
        }
        let p = p.trim();
        if p.is_empty() {
            continue;
        }
        if count >= limits.max_keyframes {
            return Err(limit_attr(
                tag,
                attr,
                format!("{attr} count out of bounds on <{tag}>"),
            ));
        }
        if count > 0 {
            clean.push(';');
        }
        push_item(p, &mut clean)?;
        count += 1;
    }
    if count == 0 {
        let msg = empty_err.map_or_else(
            || format!("{attr} count out of bounds on <{tag}>"),
            |m| format!("{m} on <{tag}>"),
        );
        return Err(bad_attr(tag, attr, msg));
    }
    Ok(clean)
}

pub(in super::super) fn validate_anim(
    kind: AnimKind,
    attrs: &[(&str, Cow<'_, str>)],
    limits: &SvgLimits,
) -> SanitizeResult<Vec<(&'static str, String)>> {
    let tag = kind.tag();
    let is_dasharray = kind != AnimKind::AnimateTransform
        && attrs
            .iter()
            .find(|(k, _)| *k == "attributeName")
            .is_some_and(|(_, v)| v == "stroke-dasharray");
    let mut out = Vec::new();
    let mut has_attr = false;
    let mut has_dur = false;
    let mut has_values_or_to = false;

    for (name, val) in attrs {
        let val: &str = val;
        check_forbidden_attr(tag, name, val)?;
        match *name {
            "attributeName" => {
                let ok = match kind {
                    AnimKind::AnimateTransform => val == "transform",
                    _ => matches!(
                        val,
                        "r" | "cx"
                            | "cy"
                            | "rx"
                            | "ry"
                            | "x"
                            | "y"
                            | "width"
                            | "height"
                            | "x1"
                            | "y1"
                            | "x2"
                            | "y2"
                            | "opacity"
                            | "fill-opacity"
                            | "stroke-opacity"
                            | "stroke-width"
                            | "stroke-dashoffset"
                            | "stroke-dasharray"
                    ),
                };
                if !ok {
                    return Err(SvgDiagnostic::err_attr(
                        SvgDiagnosticKind::DisallowedAttribute,
                        tag,
                        "attributeName",
                        format!("disallowed attributeName {val:?} on <{tag}>"),
                    ));
                }
                has_attr = true;
                out.push(("attributeName", val.to_owned()));
            }
            "type" if kind == AnimKind::AnimateTransform => {
                if !matches!(
                    val,
                    "translate" | "scale" | "rotate" | "skewX" | "skewY"
                ) {
                    return Err(bad_attr(
                        tag,
                        "type",
                        format!("disallowed type {val:?} on <{tag}>"),
                    ));
                }
                out.push(("type", val.to_owned()));
            }
            "dur" => {
                let dur = if kind == AnimKind::Set && val.trim() == "indefinite" {
                    "indefinite".to_owned()
                } else {
                    parse_clock_attr(tag, "dur", val, limits.min_dur_secs, limits.max_clock_secs)?
                };
                has_dur = true;
                out.push(("dur", dur));
            }
            "begin" => {
                let begin = parse_clock_attr(
                    tag,
                    "begin",
                    val,
                    -limits.max_clock_secs,
                    limits.max_clock_secs,
                )?;
                out.push(("begin", begin));
            }
            "repeatCount" => {
                let t = val.trim();
                if t == "indefinite" {
                    out.push(("repeatCount", "indefinite".to_owned()));
                } else {
                    let n = parse_finite(tag, "repeatCount", t)?;
                    if !(0.001..=limits.max_repeat_count).contains(&n) {
                        return Err(limit_attr(
                            tag,
                            "repeatCount",
                            format!("invalid repeatCount {val:?} on <{tag}>"),
                        ));
                    }
                    out.push(("repeatCount", fmt_num(n)));
                }
            }
            "calcMode" => out.push((
                "calcMode",
                exact_enum(
                    tag,
                    "calcMode",
                    val,
                    &["linear", "discrete", "spline", "paced"],
                )?,
            )),
            "fill" => out.push(("fill", exact_enum(tag, "fill", val, &["freeze", "remove"])?)),
            "additive" => out.push((
                "additive",
                exact_enum(tag, "additive", val, &["replace", "sum"])?,
            )),
            "values" => {
                let clean = validate_keyframe_list(
                    tag,
                    "values",
                    val,
                    limits,
                    Some("empty values"),
                    |p, clean| {
                        if is_dasharray {
                            validate_dasharray_into(tag, p, limits, clean)
                        } else {
                            let nums = parse_numbers(tag, "values", p, 3)?;
                            if nums.is_empty() || nums.iter().any(|&n| n.abs() > 36_000.0) {
                                return Err(bad_attr(
                                    tag,
                                    "values",
                                    format!("invalid keyframe value {p:?} on <{tag}>"),
                                ));
                            }
                            push_fmt_num_list(clean, &nums);
                            Ok(())
                        }
                    },
                )?;
                has_values_or_to = true;
                out.push(("values", clean));
            }
            "from" | "to" | "by" => {
                let key = match *name {
                    "from" => "from",
                    "to" => "to",
                    _ => "by",
                };
                if is_dasharray {
                    if key == "by" {
                        return Err(bad_attr(
                            tag,
                            "by",
                            format!("'by' is not supported for stroke-dasharray on <{tag}>"),
                        ));
                    }
                    let clean = validate_dasharray(tag, val, limits)?;
                    if key != "from" {
                        has_values_or_to = true;
                    }
                    out.push((key, clean));
                } else {
                    let nums = parse_numbers(tag, key, val, 3)?;
                    if nums.is_empty() || nums.iter().any(|&n| n.abs() > 36_000.0) {
                        return Err(bad_attr(
                            tag,
                            key,
                            format!("invalid {name} {val:?} on <{tag}>"),
                        ));
                    }
                    if key != "from" {
                        has_values_or_to = true;
                    }
                    out.push((key, fmt_num_list(&nums)));
                }
            }
            "keyTimes" => {
                let clean =
                    validate_keyframe_list(tag, "keyTimes", val, limits, None, |p, clean| {
                        let n = parse_finite(tag, "keyTimes", p)?;
                        if !(0.0..=1.0).contains(&n) {
                            return Err(bad_attr(
                                tag,
                                "keyTimes",
                                format!("keyTimes value {p:?} out of [0, 1] on <{tag}>"),
                            ));
                        }
                        push_fmt_num(clean, n);
                        Ok(())
                    })?;
                out.push(("keyTimes", clean));
            }
            "keySplines" => {
                let clean =
                    validate_keyframe_list(tag, "keySplines", val, limits, None, |p, clean| {
                        let nums = parse_numbers(tag, "keySplines", p, 4)?;
                        if nums.len() != 4
                            || !(0.0..=1.0).contains(&nums[0])
                            || !(0.0..=1.0).contains(&nums[2])
                            || !(limits.min_spline_y..=limits.max_spline_y).contains(&nums[1])
                            || !(limits.min_spline_y..=limits.max_spline_y).contains(&nums[3])
                        {
                            return Err(bad_attr(
                                tag,
                                "keySplines",
                                format!("invalid keySplines segment {p:?} on <{tag}>"),
                            ));
                        }
                        push_fmt_num_list(clean, &nums);
                        Ok(())
                    })?;
                out.push(("keySplines", clean));
            }
            "id" | "attributeType" => {}
            other => {
                return Err(SvgDiagnostic::err_attr(
                    SvgDiagnosticKind::DisallowedAttribute,
                    tag,
                    other,
                    format!("disallowed attribute {other:?} on <{tag}>"),
                ));
            }
        }
    }
    if !has_attr || !has_values_or_to || (kind != AnimKind::Set && !has_dur) {
        return Err(SvgDiagnostic::err_element(
            SvgDiagnosticKind::InvalidValue,
            tag,
            format!("incomplete <{tag}> element"),
        ));
    }
    Ok(out)
}
