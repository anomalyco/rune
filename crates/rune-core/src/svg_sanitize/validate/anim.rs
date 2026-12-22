#![forbid(unsafe_code)]
//! `<animate>`, `<animateTransform>` and `<set>` attribute validators for
//! [`super::super::sanitize_svg`].

use super::super::scratch::{AttrBuf, RawAttrBuf, WorkScratch};
use super::super::values::{
    bad_attr, limit_attr, parse_clock, parse_finite, parse_numbers_into, push_fmt_num,
    push_fmt_num_list, validate_dasharray_into,
};
use super::super::{AnimKind, SanitizeResult, SvgDiagnostic, SvgDiagnosticKind, SvgLimits};
use super::check_forbidden_attr;

fn exact_enum<'a>(tag: &str, attr: &str, val: &'a str, ok: &[&str]) -> SanitizeResult<&'a str> {
    if ok.contains(&val) {
        Ok(val)
    } else {
        Err(bad_attr(
            tag,
            attr,
            format!("invalid {attr} {val:?} on <{tag}>"),
        ))
    }
}

fn push_clock_attr(
    tag: &str,
    attr: &str,
    val: &str,
    min: f32,
    max: f32,
    out: &mut String,
) -> SanitizeResult<()> {
    let secs = parse_clock(tag, attr, val)?;
    if !(min..=max).contains(&secs) {
        return Err(limit_attr(
            tag,
            attr,
            format!("{attr} {val:?} out of bounds on <{tag}>"),
        ));
    }
    push_fmt_num(out, secs);
    out.push('s');
    Ok(())
}

fn validate_keyframe_list_into(
    tag: &str,
    attr: &str,
    val: &str,
    limits: &SvgLimits,
    empty_err: Option<&str>,
    clean: &mut String,
    mut push_item: impl FnMut(&str, &mut String) -> SanitizeResult<()>,
) -> SanitizeResult<()> {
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
        push_item(p, clean)?;
        count += 1;
    }
    if count == 0 {
        let msg = empty_err.map_or_else(
            || format!("{attr} count out of bounds on <{tag}>"),
            |m| format!("{m} on <{tag}>"),
        );
        return Err(bad_attr(tag, attr, msg));
    }
    Ok(())
}

pub(in super::super) fn validate_anim(
    kind: AnimKind,
    src: &str,
    attrs: &RawAttrBuf,
    out: &mut AttrBuf,
    work: &mut WorkScratch,
    limits: &SvgLimits,
) -> SanitizeResult<()> {
    out.clear();
    let tag = kind.tag();
    let is_dasharray = kind != AnimKind::AnimateTransform
        && attrs
            .iter(src)
            .find(|(k, _)| *k == "attributeName")
            .is_some_and(|(_, v)| v == "stroke-dasharray");
    let mut has_attr = false;
    let mut has_dur = false;
    let mut has_values_or_to = false;

    for (name, val) in attrs.iter(src) {
        check_forbidden_attr(tag, name, val, work)?;
        match name {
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
                out.push("attributeName", val);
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
                out.push("type", val);
            }
            "dur" => {
                if kind == AnimKind::Set && val.trim() == "indefinite" {
                    out.push("dur", "indefinite");
                } else {
                    out.try_push_with("dur", |buf| {
                        push_clock_attr(tag, "dur", val, limits.min_dur_secs, limits.max_clock_secs, buf)
                    })?;
                }
                has_dur = true;
            }
            "begin" => {
                out.try_push_with("begin", |buf| {
                    push_clock_attr(
                        tag,
                        "begin",
                        val,
                        -limits.max_clock_secs,
                        limits.max_clock_secs,
                        buf,
                    )
                })?;
            }
            "repeatCount" => {
                let t = val.trim();
                if t == "indefinite" {
                    out.push("repeatCount", "indefinite");
                } else {
                    let n = parse_finite(tag, "repeatCount", t)?;
                    if !(0.001..=limits.max_repeat_count).contains(&n) {
                        return Err(limit_attr(
                            tag,
                            "repeatCount",
                            format!("invalid repeatCount {val:?} on <{tag}>"),
                        ));
                    }
                    out.push_with("repeatCount", |buf| push_fmt_num(buf, n));
                }
            }
            "calcMode" => out.push(
                "calcMode",
                exact_enum(
                    tag,
                    "calcMode",
                    val,
                    &["linear", "discrete", "spline", "paced"],
                )?,
            ),
            "fill" => out.push("fill", exact_enum(tag, "fill", val, &["freeze", "remove"])?),
            "additive" => out.push(
                "additive",
                exact_enum(tag, "additive", val, &["replace", "sum"])?,
            ),
            "values" => {
                let nums = &mut work.nums;
                out.try_push_with("values", |buf| {
                    validate_keyframe_list_into(
                        tag,
                        "values",
                        val,
                        limits,
                        Some("empty values"),
                        buf,
                        |p, clean| {
                            if is_dasharray {
                                validate_dasharray_into(tag, p, limits, clean)
                            } else {
                                parse_numbers_into(tag, "values", p, 3, nums)?;
                                if nums.is_empty() || nums.iter().any(|&n| n.abs() > 36_000.0) {
                                    return Err(bad_attr(
                                        tag,
                                        "values",
                                        format!("invalid keyframe value {p:?} on <{tag}>"),
                                    ));
                                }
                                push_fmt_num_list(clean, nums);
                                Ok(())
                            }
                        },
                    )
                })?;
                has_values_or_to = true;
            }
            "from" | "to" | "by" => {
                let key = match name {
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
                    out.try_push_with(key, |buf| validate_dasharray_into(tag, val, limits, buf))?;
                } else {
                    parse_numbers_into(tag, key, val, 3, &mut work.nums)?;
                    if work.nums.is_empty() || work.nums.iter().any(|&n| n.abs() > 36_000.0) {
                        return Err(bad_attr(
                            tag,
                            key,
                            format!("invalid {name} {val:?} on <{tag}>"),
                        ));
                    }
                    out.push_with(key, |buf| push_fmt_num_list(buf, &work.nums));
                }
                if key != "from" {
                    has_values_or_to = true;
                }
            }
            "keyTimes" => {
                out.try_push_with("keyTimes", |buf| {
                    validate_keyframe_list_into(tag, "keyTimes", val, limits, None, buf, |p, clean| {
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
                    })
                })?;
            }
            "keySplines" => {
                let nums = &mut work.nums;
                out.try_push_with("keySplines", |buf| {
                    validate_keyframe_list_into(
                        tag,
                        "keySplines",
                        val,
                        limits,
                        None,
                        buf,
                        |p, clean| {
                            parse_numbers_into(tag, "keySplines", p, 4, nums)?;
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
                            push_fmt_num_list(clean, nums);
                            Ok(())
                        },
                    )
                })?;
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
    Ok(())
}
