#![forbid(unsafe_code)]
//! Attribute and value validators for [`super::sanitize_svg`].

use super::path::validate_path_data;
use super::scan::{eq_byte, find_swar};
use super::scratch::{AttrBuf, RawAttrBuf, WorkScratch};
use super::values::{
    PresOutcome, bad_attr, limit_attr, parse_coord, parse_finite, parse_length, parse_nonneg,
    parse_numbers_into, parse_root_dim, push_fmt_num, validate_points_into,
    validate_presentation_into, validate_preserve_aspect_ratio, validate_safe_style,
    validate_transform_into,
};
use super::{SanitizeResult, ShapeKind, SvgDiagnostic, SvgDiagnosticKind, SvgLimits};

mod anim;

pub(super) use anim::validate_anim;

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

/// Every entry must contain `(`, `:`, or `@` so [`check_forbidden_attr`] can prefilter on them.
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

fn check_forbidden_attr(
    tag: &str,
    name: &str,
    val: &str,
    work: &mut WorkScratch,
) -> SanitizeResult<()> {
    // Attribute names are almost always lowercase already: borrow them and fold only when needed.
    let lower: &str = if name.bytes().any(|b| b.is_ascii_uppercase()) {
        work.lower.clear();
        work.lower.push_str(name);
        work.lower.make_ascii_lowercase();
        &work.lower
    } else {
        name
    };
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
    // Every `FORBIDDEN_REFS` entry contains `(`, `:`, or `@`, and neither ASCII-case folding nor
    // stripping whitespace/control bytes can produce those bytes from any other byte.
    let val_bytes = val.as_bytes();
    if find_swar(
        val_bytes,
        |w| eq_byte(w, b'(') | eq_byte(w, b':') | eq_byte(w, b'@'),
        |b| matches!(b, b'(' | b':' | b'@'),
    ) == val_bytes.len()
    {
        return Ok(());
    }
    // Strip ASCII whitespace and control bytes before checking schemes/functions so obfuscations
    // such as `java\tscript:` or `u r l (` cannot bypass admission.
    work.compact.clear();
    work.compact.reserve(val.len());
    work.compact.extend(
        val.bytes()
            .filter(|&b| !b.is_ascii_whitespace() && !b.is_ascii_control())
            .map(|b| b.to_ascii_lowercase() as char),
    );
    for bad in FORBIDDEN_REFS {
        if work.compact.contains(bad) {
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
    out: &mut AttrBuf,
    nums: &mut Vec<f32>,
    limits: &SvgLimits,
) -> SanitizeResult<()> {
    match validate_presentation_into(tag, name, val, out, nums, limits)? {
        PresOutcome::Emitted | PresOutcome::Drop => Ok(()),
        PresOutcome::Unknown => Err(SvgDiagnostic::err_attr(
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

pub(super) type RootMeta = (f32, f32, f32);

pub(super) fn validate_root(
    src: &str,
    attrs: &RawAttrBuf,
    pres: &mut AttrBuf,
    work: &mut WorkScratch,
    limits: &SvgLimits,
) -> SanitizeResult<RootMeta> {
    pres.clear();
    let mut view_box: Option<[f32; 4]> = None;
    let mut width: Option<f32> = None;
    let mut height: Option<f32> = None;
    let mut inline_style: Option<&str> = None;
    for (name, val) in attrs.iter(src) {
        if check_svg_xmlns("svg", name, val)? {
            continue;
        }
        if name == "xmlns:xlink" {
            if val != "http://www.w3.org/1999/xlink" {
                return Err(bad_attr(
                    "svg",
                    name,
                    format!("invalid xmlns:xlink {val:?} on <svg>"),
                ));
            }
            continue;
        }
        check_forbidden_attr("svg", name, val, work)?;
        match name {
            "viewBox" => {
                parse_numbers_into("svg", "viewBox", val, 8, &mut work.nums)?;
                if work.nums.len() != 4 {
                    return Err(bad_attr(
                        "svg",
                        "viewBox",
                        format!("invalid viewBox {val:?} on <svg>"),
                    ));
                }
                let [x, y, w, h] = [work.nums[0], work.nums[1], work.nums[2], work.nums[3]];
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
            "style" => inline_style = Some(val),
            "id" | "class" | "role" | "aria-hidden" | "aria-label" | "focusable" | "tabindex" => {}
            _ if name.starts_with("data-") => {}
            other => apply_presentation("svg", other, val, pres, &mut work.nums, limits)?,
        }
    }
    if let Some(style) = inline_style {
        validate_safe_style("svg", style, pres, &mut work.nums, limits)?;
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
    Ok((side, tx, ty))
}

/// Validates attributes on skipped metadata elements (`<title>`, `<desc>`) fail-closed.
pub(super) fn validate_metadata(
    tag: &str,
    src: &str,
    attrs: &RawAttrBuf,
    work: &mut WorkScratch,
) -> SanitizeResult<()> {
    for (name, val) in attrs.iter(src) {
        if check_svg_xmlns(tag, name, val)? {
            continue;
        }
        check_forbidden_attr(tag, name, val, work)?;
        let allowed = matches!(
            name,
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
        if name == "xml:space" {
            check_enum(tag, "xml:space", val, &["default", "preserve"])?;
        }
    }
    Ok(())
}

pub(super) fn validate_group(
    src: &str,
    attrs: &RawAttrBuf,
    parent_ctm: [f64; 6],
    out: &mut AttrBuf,
    work: &mut WorkScratch,
    limits: &SvgLimits,
) -> SanitizeResult<[f64; 6]> {
    out.clear();
    let mut ctm = parent_ctm;
    let mut inline_style: Option<&str> = None;
    for (name, val) in attrs.iter(src) {
        if check_svg_xmlns("g", name, val)? {
            continue;
        }
        check_forbidden_attr("g", name, val, work)?;
        match name {
            "transform" => {
                ctm = out.try_set_with("transform", |buf| {
                    validate_transform_into("g", val, parent_ctm, limits, buf, &mut work.nums)
                })?;
            }
            "style" => inline_style = Some(val),
            "id" | "class" | "role" | "aria-hidden" | "aria-label" => {}
            _ if name.starts_with("data-") => {}
            other => apply_presentation("g", other, val, out, &mut work.nums, limits)?,
        }
    }
    if let Some(style) = inline_style {
        validate_safe_style("g", style, out, &mut work.nums, limits)?;
    }
    Ok(ctm)
}

pub(super) fn validate_shape(
    kind: ShapeKind,
    src: &str,
    attrs: &RawAttrBuf,
    parent_ctm: [f64; 6],
    out: &mut AttrBuf,
    work: &mut WorkScratch,
    limits: &SvgLimits,
) -> SanitizeResult<[f64; 6]> {
    out.clear();
    let tag = kind.tag();
    let mut ctm = parent_ctm;
    let mut has_d = false;
    let mut has_points = false;
    let mut inline_style: Option<&str> = None;
    for (name, val) in attrs.iter(src) {
        if check_svg_xmlns(tag, name, val)? {
            continue;
        }
        check_forbidden_attr(tag, name, val, work)?;
        if let Some((key, nonneg)) = shape_num_attr(kind, name) {
            let n = if nonneg {
                parse_nonneg(tag, key, val, limits)?
            } else {
                parse_coord(tag, key, val, limits)?
            };
            out.push_with(key, |buf| push_fmt_num(buf, n));
            continue;
        }
        match (kind, name) {
            (ShapeKind::Path, "d") => {
                out.push("d", validate_path_data(val, limits)?);
                has_d = true;
            }
            (ShapeKind::Polyline | ShapeKind::Polygon, "points") => {
                out.try_push_with("points", |buf| {
                    validate_points_into(tag, val, limits, buf, &mut work.nums)
                })?;
                has_points = true;
            }
            (_, "transform") => {
                ctm = out.try_set_with("transform", |buf| {
                    validate_transform_into(tag, val, parent_ctm, limits, buf, &mut work.nums)
                })?;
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
            (_, "style") => inline_style = Some(val),
            (_, "id" | "class" | "role" | "aria-hidden" | "aria-label") => {}
            (_, n) if n.starts_with("data-") => {}
            (_, other) => apply_presentation(tag, other, val, out, &mut work.nums, limits)?,
        }
    }
    if let Some(style) = inline_style {
        validate_safe_style(tag, style, out, &mut work.nums, limits)?;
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
    Ok(ctm)
}
