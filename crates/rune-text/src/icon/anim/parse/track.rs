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

/// Where a track's keyframes come from, before each is parsed into its value type: the SMIL
/// sources `set`, `values`, and `from`/`to`/`by` in the combinations SMIL allows.
#[derive(Clone, Copy)]
enum Keyframes<'a> {
    /// `<set to="…">`: one keyframe, held forever (`dur` aside).
    Set(&'a str),
    /// `values="a;b;c"`: one keyframe per non-empty part, in order.
    Values(&'a str),
    FromTo(&'a str, &'a str),
    FromBy(&'a str, &'a str),
    /// `to` alone: from the element's inherited base value.
    To(&'a str),
    /// `by` alone: implicitly additive, from the animation's zero (or identity).
    By(&'a str),
}

impl<'a> Keyframes<'a> {
    /// Which source `attrs` declare, or `None` when they declare none, or an impossible pair.
    fn read(attrs: &[(&'a str, &'a str)], is_set: bool) -> Option<Self> {
        if is_set {
            return Some(Keyframes::Set(find_attr(attrs, "to")?));
        }
        if let Some(values) = find_attr(attrs, "values") {
            return Some(Keyframes::Values(values));
        }
        match (find_attr(attrs, "from"), find_attr(attrs, "to"), find_attr(attrs, "by")) {
            (Some(from), Some(to), _) => Some(Keyframes::FromTo(from, to)),
            (Some(from), None, Some(by)) => Some(Keyframes::FromBy(from, by)),
            (None, Some(to), _) => Some(Keyframes::To(to)),
            (None, None, Some(by)) => Some(Keyframes::By(by)),
            // `from` alone says nothing to animate to: the old `_` arm refused it.
            (Some(_), None, None) | (None, None, None) => None,
        }
    }
}

/// Parses each non-empty part of a `values` list into `out`, bounded: at most `MAX_KEYFRAMES` keep
/// their value, and a list with more parts than that is refused rather than truncated.
fn push_values<T>(raw: &str, out: &mut Vec<T>, mut parse: impl FnMut(&str) -> Option<T>) -> Option<()> {
    let mut parts = 0usize;
    for part in raw.split(';') {
        parts += 1;
        if parts > MAX_KEYFRAMES + 1 {
            return None;
        }
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        if out.len() >= MAX_KEYFRAMES {
            return None;
        }
        out.push(parse(part)?);
    }
    Some(())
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
    let dash = |raw: &str, additive: bool| dash::parse_dash_array(raw, vb_diag, additive);
    let mut values = Vec::new();
    let mut extra_additive = false;
    match Keyframes::read(attrs, is_set)? {
        Keyframes::Set(to) => values.push(dash(to, false)?),
        Keyframes::Values(raw) => push_values(raw, &mut values, |raw| dash(raw, additive_sum))?,
        Keyframes::FromTo(from, to) => {
            values.push(dash(from, additive_sum)?);
            values.push(dash(to, additive_sum)?);
        }
        Keyframes::FromBy(from, by) => {
            let fv = dash(from, additive_sum)?;
            let bv = dash(by, true)?;
            values.push(fv);
            values.push(dash::add_dash_array(fv, bv, !additive_sum)?);
        }
        Keyframes::To(to) => {
            values.push(base_dash_array(stack));
            values.push(dash(to, false)?);
        }
        Keyframes::By(by) => {
            let bv = dash(by, true)?;
            values.push(DashArray::zeros(bv.len));
            values.push(bv);
            extra_additive = true;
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
        (TrackValues::Dash(dash_vals), extra)
    } else {
        let scalar = |raw: &str, additive: bool| parse_key_val(raw, attr, additive, vb_diag);
        let mut scalar_vals = Vec::new();
        let mut extra_additive = false;
        match Keyframes::read(attrs, is_set)? {
            Keyframes::Set(to) => scalar_vals.push(scalar(to, false)?),
            Keyframes::Values(raw) => push_values(raw, &mut scalar_vals, |raw| scalar(raw, additive_sum))?,
            Keyframes::FromTo(from, to) => {
                scalar_vals.push(scalar(from, additive_sum)?);
                scalar_vals.push(scalar(to, additive_sum)?);
            }
            Keyframes::FromBy(from, by) => {
                let fv = scalar(from, additive_sum)?;
                let bv = scalar(by, true)?;
                let len = fv.len.max(bv.len);
                let tv = KeyVal {
                    v: [fv.v[0] + bv.v[0], fv.v[1] + bv.v[1], fv.v[2] + bv.v[2]],
                    len,
                };
                scalar_vals.push(fv);
                scalar_vals.push(clamp_key_val(tv, attr, additive_sum));
            }
            Keyframes::To(to) => {
                scalar_vals.push(default_base_key_val(stack, attr)?);
                scalar_vals.push(scalar(to, false)?);
                // On a transform with an existing static base transform, `to`-only interpolates
                // relative to the underlying transform rather than discarding it.
                if matches!(attr, AttrKind::Transform(_)) && parent.has_transform {
                    extra_additive = true;
                }
            }
            Keyframes::By(by) => {
                // SMIL `by`-only animation is implicitly additive (`additive="sum"`):
                // for `scale`, identity is `(1, 1)` so `by` interpolates `(1, 1) -> (1 + bx, 1 + by)`;
                // for all other attributes, identity is `0` so `by` interpolates `0 -> by` (signed!).
                let bv = scalar(by, true)?;
                if matches!(attr, AttrKind::Transform(TransformKind::Scale)) {
                    scalar_vals.push(KeyVal { v: [1.0, 1.0, 0.0], len: 2 });
                    scalar_vals.push(clamp_key_val(KeyVal { v: [1.0 + bv.v[0], 1.0 + bv.v[1], 0.0], len: 2 }, attr, false));
                } else {
                    scalar_vals.push(KeyVal { v: [0.0; 3], len: bv.len });
                    scalar_vals.push(bv);
                }
                extra_additive = true;
            }
        }
        (TrackValues::Scalar(scalar_vals), extra_additive)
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
        (Vec::new(), Vec::new())
    } else if calc_mode == CalcMode::Paced {
        // SMIL 3.0: `calcMode="paced"` ignores `keyTimes`/`keySplines` and paces at constant
        // velocity by cumulative Euclidean distance between keyframes.
        (paced_key_times(&values), Vec::new())
    } else {
        let kt = match find_attr(attrs, "keyTimes") {
            Some(raw) => parse_key_times(raw, val_count, calc_mode)?,
            None => uniform_key_times(val_count, calc_mode),
        };
        let ks = if calc_mode == CalcMode::Spline {
            match find_attr(attrs, "keySplines") {
                Some(raw) => parse_key_splines(raw, val_count - 1)?,
                None => vec![[0.0, 0.0, 1.0, 1.0]; val_count - 1],
            }
        } else {
            Vec::new()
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
