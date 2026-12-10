//! Animation tracks: `<animate>`, `<animateTransform>` and `<set>` read against the inherited
//! base values on the element stack.

use super::*;
use super::keys::{clamp_key_val, paced_key_times, parse_clock, parse_key_splines, parse_key_times, parse_key_val, uniform_key_times};
use super::scan::{find_attr, parse_finite};

fn base_attr_value(stack: &[StackEntry<'_>], attr: AttrKind) -> Option<f32> {
    let parent = stack.last()?;
    let inherited = |get: fn(PaintProps) -> Option<f32>, default: f32| {
        stack.iter().rev().filter_map(|e| e.base_paint).find_map(get).unwrap_or(default)
    };
    match attr {
        AttrKind::Opacity => Some(parent.base_opacity),
        AttrKind::FillOpacity => Some(inherited(|p| p.fill_opacity, 1.0)),
        AttrKind::StrokeOpacity => Some(inherited(|p| p.stroke_opacity, 1.0)),
        AttrKind::StrokeWidth => Some(inherited(|p| p.stroke_width, 1.0)),
        AttrKind::StrokeDashoffset => Some(inherited(|p| p.stroke_dashoffset, 0.0)),
        AttrKind::StrokeDasharray => None,
        AttrKind::R => match parent.base_geom {
            Some(BaseGeom::Circle { r, .. }) => Some(r),
            _ => None,
        },
        AttrKind::Cx => match parent.base_geom {
            Some(BaseGeom::Circle { cx, .. }) | Some(BaseGeom::Ellipse { cx, .. }) => Some(cx),
            _ => None,
        },
        AttrKind::Cy => match parent.base_geom {
            Some(BaseGeom::Circle { cy, .. }) | Some(BaseGeom::Ellipse { cy, .. }) => Some(cy),
            _ => None,
        },
        AttrKind::Rx => match parent.base_geom {
            Some(BaseGeom::Ellipse { rx, .. }) => Some(rx),
            Some(BaseGeom::Rect { rx, .. }) => Some(rx.unwrap_or(0.0)),
            _ => None,
        },
        AttrKind::Ry => match parent.base_geom {
            Some(BaseGeom::Ellipse { ry, .. }) => Some(ry),
            Some(BaseGeom::Rect { rx, ry, .. }) => Some(ry.or(rx).unwrap_or(0.0)),
            _ => None,
        },
        AttrKind::X => match parent.base_geom {
            Some(BaseGeom::Rect { x, .. }) => Some(x),
            _ => None,
        },
        AttrKind::Y => match parent.base_geom {
            Some(BaseGeom::Rect { y, .. }) => Some(y),
            _ => None,
        },
        AttrKind::Width => match parent.base_geom {
            Some(BaseGeom::Rect { w, .. }) => Some(w),
            _ => None,
        },
        AttrKind::Height => match parent.base_geom {
            Some(BaseGeom::Rect { h, .. }) => Some(h),
            _ => None,
        },
        AttrKind::X1 => match parent.base_geom {
            Some(BaseGeom::Line { x1, .. }) => Some(x1),
            _ => None,
        },
        AttrKind::Y1 => match parent.base_geom {
            Some(BaseGeom::Line { y1, .. }) => Some(y1),
            _ => None,
        },
        AttrKind::X2 => match parent.base_geom {
            Some(BaseGeom::Line { x2, .. }) => Some(x2),
            _ => None,
        },
        AttrKind::Y2 => match parent.base_geom {
            Some(BaseGeom::Line { y2, .. }) => Some(y2),
            _ => None,
        },
        AttrKind::Transform(_) => None,
    }
}

fn base_dash_array(stack: &[StackEntry<'_>]) -> DashArray {
    stack.iter().rev().filter_map(|e| e.base_paint).find_map(|p| p.stroke_dasharray).unwrap_or(DashArray::NONE)
}

fn parse_dash_track_values(
    attrs: &[(&str, &str)],
    is_set: bool,
    additive_sum: bool,
    stack: &[StackEntry<'_>],
    vb_diag: f32,
) -> Option<(Vec<DashArray>, bool)> {
    let mut values = Vec::new();
    let mut extra_additive = false;
    if is_set {
        values.push(dash::parse_dash_array(find_attr(attrs, "to")?, vb_diag, false)?);
    } else if let Some(raw_vals) = find_attr(attrs, "values") {
        let mut raw_parts = 0usize;
        for part in raw_vals.split(';') {
            raw_parts += 1;
            if raw_parts > MAX_KEYFRAMES + 1 {
                return None;
            }
            let t = part.trim();
            if t.is_empty() {
                continue;
            }
            if values.len() >= MAX_KEYFRAMES {
                return None;
            }
            values.push(dash::parse_dash_array(t, vb_diag, additive_sum)?);
        }
    } else {
        match (find_attr(attrs, "from"), find_attr(attrs, "to"), find_attr(attrs, "by")) {
            (Some(f), Some(t), _) => {
                values.push(dash::parse_dash_array(f, vb_diag, additive_sum)?);
                values.push(dash::parse_dash_array(t, vb_diag, additive_sum)?);
            }
            (Some(f), None, Some(b)) => {
                let fv = dash::parse_dash_array(f, vb_diag, additive_sum)?;
                let bv = dash::parse_dash_array(b, vb_diag, true)?;
                let tv = dash::add_dash_array(fv, bv, !additive_sum)?;
                values.push(fv);
                values.push(tv);
            }
            (None, Some(t), _) => {
                values.push(base_dash_array(stack));
                values.push(dash::parse_dash_array(t, vb_diag, false)?);
            }
            (None, None, Some(b)) => {
                let bv = dash::parse_dash_array(b, vb_diag, true)?;
                values.push(DashArray::zeros(bv.len));
                values.push(bv);
                extra_additive = true;
            }
            _ => return None,
        }
    }
    Some((values, extra_additive))
}

pub(super) fn parse_track(tag: &str, attrs: &[(&str, &str)], target: u16, stack: &[StackEntry<'_>], vb_diag: f32) -> Option<Track> {
    let parent = stack.last()?;
    let attr_name = find_attr(attrs, "attributeName")?.trim();
    let is_set = tag == "set";
    let attr = if tag == "animateTransform" {
        if attr_name != "transform" {
            return None;
        }
        let kind = match find_attr(attrs, "type").map(str::trim).unwrap_or("translate") {
            "translate" => TransformKind::Translate,
            "scale" => TransformKind::Scale,
            "rotate" => TransformKind::Rotate,
            "skewX" => TransformKind::SkewX,
            "skewY" => TransformKind::SkewY,
            _ => return None,
        };
        AttrKind::Transform(kind)
    } else {
        match attr_name {
            "r" => AttrKind::R,
            "cx" => AttrKind::Cx,
            "cy" => AttrKind::Cy,
            "rx" => AttrKind::Rx,
            "ry" => AttrKind::Ry,
            "x" => AttrKind::X,
            "y" => AttrKind::Y,
            "width" => AttrKind::Width,
            "height" => AttrKind::Height,
            "x1" => AttrKind::X1,
            "y1" => AttrKind::Y1,
            "x2" => AttrKind::X2,
            "y2" => AttrKind::Y2,
            "opacity" => AttrKind::Opacity,
            "fill-opacity" => AttrKind::FillOpacity,
            "stroke-opacity" => AttrKind::StrokeOpacity,
            "stroke-width" => AttrKind::StrokeWidth,
            "stroke-dashoffset" => AttrKind::StrokeDashoffset,
            "stroke-dasharray" => AttrKind::StrokeDasharray,
            _ => return None,
        }
    };

    // `begin`: absent defaults to 0.0; if present, MUST parse as a finite clock value (rejects
    // event-bases like "click" or "indefinite" rather than silently auto-playing at 0).
    let begin = match find_attr(attrs, "begin") {
        None => 0.0,
        Some(raw) => {
            let b = parse_clock(raw)?;
            if !(-MAX_CLOCK_SECS..=MAX_CLOCK_SECS).contains(&b) {
                return None;
            }
            b
        }
    };

    // `dur`: required finite `[MIN_DUR_SECS, MAX_CLOCK_SECS]` for `<animate>`/`<animateTransform>`.
    // For `<set>`, omitted or `"indefinite"` means a single step at `begin` (`dur = None`, never
    // spinning); a specified finite `dur` must also lie in `[MIN_DUR_SECS, MAX_CLOCK_SECS]`.
    let dur = if is_set {
        match find_attr(attrs, "dur").map(str::trim) {
            None | Some("indefinite") => None,
            Some(raw) => {
                let d = parse_clock(raw)?;
                if !(MIN_DUR_SECS..=MAX_CLOCK_SECS).contains(&d) {
                    return None;
                }
                Some(d)
            }
        }
    } else {
        let d = parse_clock(find_attr(attrs, "dur")?)?;
        if !(MIN_DUR_SECS..=MAX_CLOCK_SECS).contains(&d) {
            return None;
        }
        Some(d)
    };

    let repeat = if is_set {
        Some(1.0)
    } else {
        match find_attr(attrs, "repeatCount").map(str::trim) {
            None => Some(1.0),
            Some("indefinite") => None,
            Some(raw) => {
                let n = parse_finite(raw)?;
                if !(0.0..=MAX_REPEAT_COUNT).contains(&n) || n == 0.0 {
                    return None;
                }
                Some(n)
            }
        }
    };

    let freeze = find_attr(attrs, "fill").map(str::trim) == Some("freeze");
    let additive_sum = !is_set && find_attr(attrs, "additive").map(str::trim) == Some("sum");

    let (values, extra_additive) = if attr == AttrKind::StrokeDasharray {
        let (dash_vals, extra) = parse_dash_track_values(attrs, is_set, additive_sum, stack, vb_diag)?;
        (TrackValues::Dash(dash_vals.into_boxed_slice()), extra)
    } else {
        let mut scalar_vals = Vec::new();
        let mut extra_additive = false;
        if is_set {
            let v = parse_key_val(find_attr(attrs, "to")?, attr, false, vb_diag)?;
            scalar_vals.push(v);
        } else if let Some(raw_vals) = find_attr(attrs, "values") {
            let mut raw_parts = 0usize;
            for part in raw_vals.split(';') {
                raw_parts += 1;
                if raw_parts > MAX_KEYFRAMES + 1 {
                    return None;
                }
                let t = part.trim();
                if t.is_empty() {
                    continue;
                }
                if scalar_vals.len() >= MAX_KEYFRAMES {
                    return None;
                }
                scalar_vals.push(parse_key_val(t, attr, additive_sum, vb_diag)?);
            }
        } else {
            let from_raw = find_attr(attrs, "from");
            let to_raw = find_attr(attrs, "to");
            let by_raw = find_attr(attrs, "by");
            match (from_raw, to_raw, by_raw) {
                (Some(f), Some(t), _) => {
                    scalar_vals.push(parse_key_val(f, attr, additive_sum, vb_diag)?);
                    scalar_vals.push(parse_key_val(t, attr, additive_sum, vb_diag)?);
                }
                (Some(f), None, Some(b)) => {
                    let fv = parse_key_val(f, attr, additive_sum, vb_diag)?;
                    let bv = parse_key_val(b, attr, true, vb_diag)?;
                    let len = fv.len.max(bv.len);
                    let tv = KeyVal {
                        v: [fv.v[0] + bv.v[0], fv.v[1] + bv.v[1], fv.v[2] + bv.v[2]],
                        len,
                    };
                    scalar_vals.push(fv);
                    scalar_vals.push(clamp_key_val(tv, attr, additive_sum));
                }
                (None, Some(t), _) => {
                    let base = default_base_key_val(stack, attr)?;
                    scalar_vals.push(base);
                    scalar_vals.push(parse_key_val(t, attr, false, vb_diag)?);
                    // On a transform with an existing static base transform, `to`-only interpolates
                    // relative to the underlying transform rather than discarding it.
                    if matches!(attr, AttrKind::Transform(_)) && parent.has_transform {
                        extra_additive = true;
                    }
                }
                (None, None, Some(b)) => {
                    // SMIL `by`-only animation is implicitly additive (`additive="sum"`):
                    // for `scale`, identity is `(1, 1)` so `by` interpolates `(1, 1) -> (1 + bx, 1 + by)`;
                    // for all other attributes, identity is `0` so `by` interpolates `0 -> by` (signed!).
                    let bv = parse_key_val(b, attr, true, vb_diag)?;
                    if matches!(attr, AttrKind::Transform(TransformKind::Scale)) {
                        scalar_vals.push(KeyVal { v: [1.0, 1.0, 0.0], len: 2 });
                        scalar_vals.push(clamp_key_val(KeyVal { v: [1.0 + bv.v[0], 1.0 + bv.v[1], 0.0], len: 2 }, attr, false));
                    } else {
                        scalar_vals.push(KeyVal { v: [0.0; 3], len: bv.len });
                        scalar_vals.push(bv);
                    }
                    extra_additive = true;
                }
                _ => return None,
            }
        }
        (TrackValues::Scalar(scalar_vals.into_boxed_slice()), extra_additive)
    };

    let val_count = values.len();
    if val_count == 0 || (!is_set && val_count < 2) {
        return None;
    }

    let calc_mode = if is_set {
        CalcMode::Discrete
    } else {
        match find_attr(attrs, "calcMode").map(str::trim) {
            None | Some("linear") => CalcMode::Linear,
            Some("discrete") => CalcMode::Discrete,
            Some("spline") => CalcMode::Spline,
            Some("paced") => CalcMode::Paced,
            _ => return None,
        }
    };

    let (key_times, key_splines) = if is_set || val_count < 2 {
        (Box::default(), Box::default())
    } else if calc_mode == CalcMode::Paced {
        // SMIL 3.0: `calcMode="paced"` ignores `keyTimes`/`keySplines` and paces at constant
        // velocity by cumulative Euclidean distance between keyframes.
        (paced_key_times(&values), Box::default())
    } else {
        let kt = match find_attr(attrs, "keyTimes") {
            Some(raw) => parse_key_times(raw, val_count, calc_mode)?,
            None => uniform_key_times(val_count, calc_mode),
        };
        let ks = if calc_mode == CalcMode::Spline {
            match find_attr(attrs, "keySplines") {
                Some(raw) => parse_key_splines(raw, val_count - 1)?,
                None => vec![[0.0, 0.0, 1.0, 1.0]; val_count - 1].into_boxed_slice(),
            }
        } else {
            Box::default()
        };
        (kt, ks)
    };

    Some(Track {
        target,
        attr,
        begin,
        dur,
        repeat,
        freeze,
        additive_sum: additive_sum || extra_additive,
        is_set,
        calc_mode,
        values,
        key_times,
        key_splines,
    })
}

fn default_base_key_val(stack: &[StackEntry<'_>], attr: AttrKind) -> Option<KeyVal> {
    match attr {
        AttrKind::Transform(TransformKind::Scale) => Some(KeyVal { v: [1.0, 1.0, 0.0], len: 2 }),
        AttrKind::Transform(TransformKind::Translate) => Some(KeyVal { v: [0.0, 0.0, 0.0], len: 2 }),
        AttrKind::Transform(TransformKind::Rotate) => Some(KeyVal { v: [0.0, 0.0, 0.0], len: 3 }),
        AttrKind::Transform(TransformKind::SkewX | TransformKind::SkewY) => Some(KeyVal::scalar(0.0)),
        _ => Some(KeyVal::scalar(base_attr_value(stack, attr)?)),
    }
}
