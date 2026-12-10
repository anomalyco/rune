#![forbid(unsafe_code)]
//! Attribute and value validators for [`super::sanitize_svg`].

use std::borrow::Cow;

use super::path::validate_path_data;
use super::values::{
    Pres, bad_attr, fmt_num, fmt_num_list, limit_attr, parse_clock, parse_coord, parse_finite,
    parse_length, parse_nonneg, parse_numbers, parse_root_dim, push_fmt_num, push_fmt_num_list,
    set_attr, validate_dasharray, validate_dasharray_into, validate_points, validate_presentation,
    validate_preserve_aspect_ratio, validate_safe_style, validate_transform,
};
use super::{AnimKind, SanitizeResult, ShapeKind, SvgDiagnostic, SvgDiagnosticKind, SvgLimits};

const FORBIDDEN_ATTRS: [&str; 17] = [
    "href",
    "src",
    "action",
    "formaction",
    "data",
    "poster",
    "background",
    "dynsrc",
    "lowsrc",
    "filter",
    "clip-path",
    "clippath",
    "mask",
    "marker",
    "marker-start",
    "marker-mid",
    "marker-end",
];

const FORBIDDEN_REFS: [&str; 15] = [
    "url(",
    "javascript:",
    "vbscript:",
    "data:",
    "http:",
    "https:",
    "file:",
    "ftp:",
    "blob:",
    "filesystem:",
    "about:",
    "ws:",
    "wss:",
    "expression(",
    "@import",
];

fn check_forbidden_attr(tag: &str, name: &str, val: &str) -> SanitizeResult<()> {
    // Attribute names are almost always lowercase already: borrow them and fold only when needed.
    let lower: Cow<'_, str> = if name.bytes().any(|b| b.is_ascii_uppercase()) {
        Cow::Owned(name.to_ascii_lowercase())
    } else {
        Cow::Borrowed(name)
    };
    let lower = lower.as_ref();
    let local = lower.rsplit_once(':').map_or(lower, |(_, l)| l);
    if lower.starts_with("on")
        || local.starts_with("on")
        || FORBIDDEN_ATTRS.contains(&lower)
        || FORBIDDEN_ATTRS.contains(&local)
    {
        return Err(SvgDiagnostic::err_attr(
            SvgDiagnosticKind::DisallowedAttribute,
            tag,
            name,
            format!("disallowed attribute {name:?} on <{tag}>"),
        ));
    }
    // Strip ASCII whitespace and control bytes before checking schemes/functions so obfuscations
    // such as `java\tscript:` or `u r l (` cannot bypass admission.
    // Sized for the value it filters, so an ASCII value lands in one allocation.
    let mut compact = String::with_capacity(val.len());
    compact.extend(
        val.bytes()
            .filter(|&b| !b.is_ascii_whitespace() && !b.is_ascii_control())
            .map(|b| b.to_ascii_lowercase() as char),
    );
    for bad in FORBIDDEN_REFS {
        if compact.contains(bad) {
            return Err(SvgDiagnostic::err_attr(
                SvgDiagnosticKind::DisallowedReference,
                tag,
                name,
                format!("disallowed reference {bad:?} in attribute {name:?} on <{tag}>"),
            ));
        }
    }
    Ok(())
}

fn check_svg_xmlns(tag: &str, name: &str, val: &str) -> SanitizeResult<bool> {
    if name != "xmlns" {
        return Ok(false);
    }
    if val != "http://www.w3.org/2000/svg" {
        return Err(bad_attr(
            tag,
            name,
            format!("invalid xmlns {val:?} on <{tag}>"),
        ));
    }
    Ok(true)
}

fn apply_presentation(
    tag: &str,
    name: &str,
    val: &str,
    out: &mut Vec<(&'static str, String)>,
    limits: &SvgLimits,
) -> SanitizeResult<()> {
    match validate_presentation(tag, name, val, limits)? {
        Pres::Emit(k, v) => {
            set_attr(out, k, v);
            Ok(())
        }
        Pres::Drop => Ok(()),
        Pres::Unknown => Err(SvgDiagnostic::err_attr(
            SvgDiagnosticKind::DisallowedAttribute,
            tag,
            name,
            format!("disallowed attribute {name:?} on <{tag}>"),
        )),
    }
}

fn check_enum(tag: &str, attr: &str, val: &str, ok: &[&str]) -> SanitizeResult<()> {
    if ok.contains(&val.trim()) {
        Ok(())
    } else {
        Err(bad_attr(
            tag,
            attr,
            format!("invalid {attr} {val:?} on <{tag}>"),
        ))
    }
}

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

fn shape_num_attr(kind: ShapeKind, name: &str) -> Option<(&'static str, bool)> {
    match (kind, name) {
        (ShapeKind::Circle | ShapeKind::Ellipse, "cx") => Some(("cx", false)),
        (ShapeKind::Circle | ShapeKind::Ellipse, "cy") => Some(("cy", false)),
        (ShapeKind::Circle, "r") => Some(("r", true)),
        (ShapeKind::Ellipse | ShapeKind::Rect, "rx") => Some(("rx", true)),
        (ShapeKind::Ellipse | ShapeKind::Rect, "ry") => Some(("ry", true)),
        (ShapeKind::Rect, "x") => Some(("x", false)),
        (ShapeKind::Rect, "y") => Some(("y", false)),
        (ShapeKind::Rect, "width") => Some(("width", true)),
        (ShapeKind::Rect, "height") => Some(("height", true)),
        (ShapeKind::Line, "x1") => Some(("x1", false)),
        (ShapeKind::Line, "y1") => Some(("y1", false)),
        (ShapeKind::Line, "x2") => Some(("x2", false)),
        (ShapeKind::Line, "y2") => Some(("y2", false)),
        _ => None,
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

pub(super) type RootMeta = (f32, f32, f32, Vec<(&'static str, String)>);

pub(super) fn validate_root(
    attrs: &[(&str, String)],
    limits: &SvgLimits,
) -> SanitizeResult<RootMeta> {
    let mut view_box: Option<[f32; 4]> = None;
    let mut width: Option<f32> = None;
    let mut height: Option<f32> = None;
    let mut pres = Vec::new();
    let mut inline_style: Option<&str> = None;
    for (name, val) in attrs {
        if check_svg_xmlns("svg", name, val)? {
            continue;
        }
        if *name == "xmlns:xlink" {
            if val != "http://www.w3.org/1999/xlink" {
                return Err(bad_attr(
                    "svg",
                    name,
                    format!("invalid xmlns:xlink {val:?} on <svg>"),
                ));
            }
            continue;
        }
        check_forbidden_attr("svg", name, val)?;
        match *name {
            "viewBox" => {
                let nums = parse_numbers("svg", "viewBox", val, 8)?;
                if nums.len() != 4 {
                    return Err(bad_attr(
                        "svg",
                        "viewBox",
                        format!("invalid viewBox {val:?} on <svg>"),
                    ));
                }
                let [x, y, w, h] = [nums[0], nums[1], nums[2], nums[3]];
                if !(-limits.max_view_dim..=limits.max_view_dim).contains(&x)
                    || !(-limits.max_view_dim..=limits.max_view_dim).contains(&y)
                    || !(limits.min_view_dim..=limits.max_view_dim).contains(&w)
                    || !(limits.min_view_dim..=limits.max_view_dim).contains(&h)
                {
                    return Err(limit_attr(
                        "svg",
                        "viewBox",
                        format!("viewBox {val:?} out of bounds on <svg>"),
                    ));
                }
                view_box = Some([x, y, w, h]);
            }
            "width" => width = parse_root_dim("width", val, limits)?,
            "height" => height = parse_root_dim("height", val, limits)?,
            "x" | "y" => {
                parse_length("svg", name, val, -limits.max_view_dim, limits.max_view_dim)?;
            }
            "version" => check_enum("svg", "version", val, &["1.0", "1.1", "2.0"])?,
            "xml:space" => check_enum("svg", "xml:space", val, &["default", "preserve"])?,
            "overflow" => check_enum(
                "svg",
                "overflow",
                val,
                &["visible", "hidden", "auto", "scroll"],
            )?,
            "preserveAspectRatio" => validate_preserve_aspect_ratio(val)?,
            "image-rendering" => check_enum(
                "svg",
                "image-rendering",
                val,
                &["auto", "optimizeSpeed", "optimizeQuality"],
            )?,
            "text-rendering" => check_enum(
                "svg",
                "text-rendering",
                val,
                &[
                    "auto",
                    "optimizeSpeed",
                    "optimizeLegibility",
                    "geometricPrecision",
                ],
            )?,
            "style" => inline_style = Some(val.as_str()),
            "id" | "class" | "role" | "aria-hidden" | "aria-label" | "focusable" | "tabindex" => {}
            _ if name.starts_with("data-") => {}
            other => apply_presentation("svg", other, val, &mut pres, limits)?,
        }
    }
    if let Some(style) = inline_style {
        validate_safe_style("svg", style, &mut pres, limits)?;
    }
    let [min_x, min_y, w, h] = match (view_box, width, height) {
        (Some(vb), _, _) => vb,
        (None, Some(w), Some(h)) => [0.0, 0.0, w, h],
        _ => {
            return Err(SvgDiagnostic::err_element(
                SvgDiagnosticKind::InvalidValue,
                "svg",
                "SVG needs viewBox or numeric width and height",
            ));
        }
    };
    let side = w.max(h);
    let tx = -min_x + (side - w) * 0.5;
    let ty = -min_y + (side - h) * 0.5;
    if !side.is_finite()
        || !tx.is_finite()
        || !ty.is_finite()
        || tx.abs() > limits.max_coord
        || ty.abs() > limits.max_coord
    {
        return Err(limit_attr(
            "svg",
            "viewBox",
            "viewBox centering translation exceeds coordinate bounds on <svg>",
        ));
    }
    Ok((side, tx, ty, pres))
}

/// Validates attributes on skipped metadata elements (`<title>`, `<desc>`) fail-closed.
pub(super) fn validate_metadata(tag: &str, attrs: &[(&str, String)]) -> SanitizeResult<()> {
    for (name, val) in attrs {
        if check_svg_xmlns(tag, name, val)? {
            continue;
        }
        check_forbidden_attr(tag, name, val)?;
        let allowed = matches!(
            *name,
            "id" | "class"
                | "lang"
                | "xml:lang"
                | "xml:space"
                | "role"
                | "aria-hidden"
                | "aria-label"
        ) || name.starts_with("data-");
        if !allowed {
            return Err(SvgDiagnostic::err_attr(
                SvgDiagnosticKind::DisallowedAttribute,
                tag,
                name,
                format!("disallowed attribute {name:?} on <{tag}>"),
            ));
        }
        if *name == "xml:space" {
            check_enum(tag, "xml:space", val, &["default", "preserve"])?;
        }
    }
    Ok(())
}

pub(super) fn validate_group(
    attrs: &[(&str, String)],
    parent_ctm: [f64; 6],
    limits: &SvgLimits,
) -> SanitizeResult<(Vec<(&'static str, String)>, [f64; 6])> {
    let mut out = Vec::new();
    let mut ctm = parent_ctm;
    let mut inline_style: Option<&str> = None;
    for (name, val) in attrs {
        if check_svg_xmlns("g", name, val)? {
            continue;
        }
        check_forbidden_attr("g", name, val)?;
        match *name {
            "transform" => {
                let (s, next) = validate_transform("g", val, parent_ctm, limits)?;
                ctm = next;
                set_attr(&mut out, "transform", s);
            }
            "style" => inline_style = Some(val.as_str()),
            "id" | "class" | "role" | "aria-hidden" | "aria-label" => {}
            _ if name.starts_with("data-") => {}
            other => apply_presentation("g", other, val, &mut out, limits)?,
        }
    }
    if let Some(style) = inline_style {
        validate_safe_style("g", style, &mut out, limits)?;
    }
    Ok((out, ctm))
}

pub(super) fn validate_shape(
    kind: ShapeKind,
    attrs: &[(&str, String)],
    parent_ctm: [f64; 6],
    limits: &SvgLimits,
) -> SanitizeResult<(Vec<(&'static str, String)>, [f64; 6])> {
    let tag = kind.tag();
    let mut out = Vec::new();
    let mut ctm = parent_ctm;
    let mut has_d = false;
    let mut has_points = false;
    let mut inline_style: Option<&str> = None;
    for (name, val) in attrs {
        if check_svg_xmlns(tag, name, val)? {
            continue;
        }
        check_forbidden_attr(tag, name, val)?;
        if let Some((key, nonneg)) = shape_num_attr(kind, name) {
            let n = if nonneg {
                parse_nonneg(tag, key, val, limits)?
            } else {
                parse_coord(tag, key, val, limits)?
            };
            out.push((key, fmt_num(n)));
            continue;
        }
        match (kind, *name) {
            (ShapeKind::Path, "d") => {
                out.push(("d", validate_path_data(val, limits)?));
                has_d = true;
            }
            (ShapeKind::Polyline | ShapeKind::Polygon, "points") => {
                out.push(("points", validate_points(tag, val, limits)?));
                has_points = true;
            }
            (_, "transform") => {
                let (s, next) = validate_transform(tag, val, parent_ctm, limits)?;
                ctm = next;
                set_attr(&mut out, "transform", s);
            }
            (_, "pathLength") => {
                let n = parse_finite(tag, "pathLength", val)?;
                if !(0.0..=1e6).contains(&n) || n == 0.0 {
                    return Err(bad_attr(
                        tag,
                        "pathLength",
                        format!("pathLength {val:?} out of bounds on <{tag}>"),
                    ));
                }
            }
            (_, "style") => inline_style = Some(val.as_str()),
            (_, "id" | "class" | "role" | "aria-hidden" | "aria-label") => {}
            (_, n) if n.starts_with("data-") => {}
            (_, other) => apply_presentation(tag, other, val, &mut out, limits)?,
        }
    }
    if let Some(style) = inline_style {
        validate_safe_style(tag, style, &mut out, limits)?;
    }
    if kind == ShapeKind::Path && !has_d {
        return Err(SvgDiagnostic::err_element(
            SvgDiagnosticKind::InvalidValue,
            tag,
            "<path> missing d attribute",
        ));
    }
    if matches!(kind, ShapeKind::Polyline | ShapeKind::Polygon) && !has_points {
        return Err(SvgDiagnostic::err_element(
            SvgDiagnosticKind::InvalidValue,
            tag,
            format!("<{tag}> missing points attribute"),
        ));
    }
    Ok((out, ctm))
}

pub(super) fn validate_anim(
    kind: AnimKind,
    attrs: &[(&str, String)],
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
        check_forbidden_attr(tag, name, val)?;
        match *name {
            "attributeName" => {
                let ok = match kind {
                    AnimKind::AnimateTransform => val == "transform",
                    _ => matches!(
                        val.as_str(),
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
                out.push(("attributeName", val.clone()));
            }
            "type" if kind == AnimKind::AnimateTransform => {
                if !matches!(
                    val.as_str(),
                    "translate" | "scale" | "rotate" | "skewX" | "skewY"
                ) {
                    return Err(bad_attr(
                        tag,
                        "type",
                        format!("disallowed type {val:?} on <{tag}>"),
                    ));
                }
                out.push(("type", val.clone()));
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
