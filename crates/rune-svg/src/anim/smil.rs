//! Bounded parser for declarative SMIL SVG animation elements:
//! `<animate>`, `<animateTransform>`, `<animateMotion>` (with `<mpath>`), and `<set>`.

use crate::compile::defs::DefsTable;
use crate::compile::shapes::{NumCursor, parse_path_d};
use crate::limits::SvgError;
use crate::xml::{NodeId, NsKind, XmlDoc};

use super::timing::{
    CalcMode, Easing, FillMode, RepeatCount, TimingSpec, parse_clock_value, parse_repeat_count,
    parse_smil_begins,
};
use super::value::{
    AnimTarget, AnimValue, MotionPath, MotionRotate, TransformKind, parse_angle_deg,
};
use super::{
    AnimTrack, MAX_ANIM_KEYFRAMES, MAX_ANIM_TOTAL_KEYFRAMES, MAX_ANIM_TRACKS, MotionTrack,
    TrackKind, ValueTrack,
};

/// Collects all declarative SMIL animation tracks in document order, enforcing strict caps.
pub(crate) fn collect_smil_tracks(
    doc: &XmlDoc,
    defs: &DefsTable,
    vp: [f32; 2],
    current_color: [u8; 4],
    tracks: &mut Vec<AnimTrack>,
    total_keyframes: &mut usize,
) -> Result<(), SvgError> {
    for id in 0..doc.nodes.len() as NodeId {
        let Some((NsKind::Svg, tag)) = doc.element_tag(id) else {
            continue;
        };
        if !matches!(tag, "animate" | "animateTransform" | "animateMotion" | "set") {
            continue;
        }
        let Some(target_node) = resolve_target_node(doc, defs, id) else {
            continue;
        };
        let is_set = tag == "set";
        let Some(timing) = parse_smil_timing(doc, id, is_set) else {
            continue;
        };
        let track_opt = match tag {
            "set" => parse_set(doc, id, vp, current_color)?,
            "animate" => parse_animate(doc, id, target_node, vp, current_color)?,
            "animateTransform" => parse_animate_transform(doc, id)?,
            "animateMotion" => parse_animate_motion(doc, defs, id)?,
            _ => None,
        };
        let Some((kind, kf_count)) = track_opt else {
            continue;
        };
        if tracks.len() >= MAX_ANIM_TRACKS {
            return Err(SvgError::new(format!(
                "SVG exceeds maximum animation track count of {MAX_ANIM_TRACKS}"
            )));
        }
        *total_keyframes = total_keyframes.saturating_add(kf_count);
        if *total_keyframes > MAX_ANIM_TOTAL_KEYFRAMES {
            return Err(SvgError::new(format!(
                "SVG exceeds maximum total animation keyframe count of {MAX_ANIM_TOTAL_KEYFRAMES}"
            )));
        }
        tracks.push(AnimTrack {
            node: target_node,
            timing,
            kind,
        });
    }
    Ok(())
}

fn resolve_target_node(doc: &XmlDoc, defs: &DefsTable, anim_node: NodeId) -> Option<NodeId> {
    let target = if let Some(href) = doc.href(anim_node) {
        // Strictly local fragment references only; ignore external URLs and `data:` URIs.
        let id = href.trim().strip_prefix('#')?;
        defs.get(id)?
    } else {
        doc.node(anim_node).parent?
    };
    let (NsKind::Svg, ttag) = doc.element_tag(target)? else {
        return None;
    };
    if matches!(
        ttag,
        "animate" | "animateTransform" | "animateMotion" | "set" | "mpath" | "script" | "style"
    ) {
        return None;
    }
    Some(target)
}

fn parse_smil_timing(doc: &XmlDoc, id: NodeId, is_set: bool) -> Option<TimingSpec> {
    let begins = parse_smil_begins(doc.attr(id, "begin"))?;
    let dur = match doc.attr(id, "dur").map(str::trim) {
        None => {
            if is_set {
                None
            } else {
                return None;
            }
        }
        Some(d) if d.eq_ignore_ascii_case("indefinite") => {
            if is_set {
                None
            } else {
                return None;
            }
        }
        Some(d) => Some(parse_clock_value(d, false, true)?),
    };
    let end = doc.attr(id, "end").and_then(|raw| {
        raw.split(';')
            .filter_map(|p| parse_clock_value(p, false, true))
            .min_by(f64::total_cmp)
    });
    let repeat_dur_raw = doc.attr(id, "repeatDur").map(str::trim);
    let repeat_dur_indef = repeat_dur_raw.is_some_and(|s| s.eq_ignore_ascii_case("indefinite"));
    let repeat_dur = if repeat_dur_indef {
        None
    } else {
        repeat_dur_raw.and_then(|s| parse_clock_value(s, false, true))
    };
    let repeat_count = match doc.attr(id, "repeatCount") {
        Some(rc) => parse_repeat_count(rc, false).unwrap_or_default(),
        None if repeat_dur_indef || repeat_dur.is_some() => RepeatCount::Indefinite,
        None => RepeatCount::Finite(1.0),
    };
    let fill = match doc.attr(id, "fill").map(str::trim) {
        Some("freeze") => FillMode::Forwards,
        _ => FillMode::None,
    };
    Some(TimingSpec {
        begins,
        dur,
        end,
        repeat_count,
        repeat_dur,
        fill,
        direction: super::timing::Direction::Normal,
        paused: false,
    })
}

fn parse_set(
    doc: &XmlDoc,
    id: NodeId,
    vp: [f32; 2],
    current_color: [u8; 4],
) -> Result<Option<(TrackKind, usize)>, SvgError> {
    let Some(attr) = doc.attr(id, "attributeName") else {
        return Ok(None);
    };
    let Some(target) = AnimTarget::from_name(attr) else {
        return Ok(None);
    };
    let Some(to_raw) = doc.attr(id, "to") else {
        return Ok(None);
    };
    let Some(val) = target.parse_value(to_raw, vp, 12.0, current_color) else {
        return Ok(None);
    };
    Ok(Some((
        TrackKind::Value(ValueTrack {
            target,
            values: Box::new([val]),
            key_times: Box::new([0.0]),
            easings: Box::new([]),
            calc_mode: CalcMode::Discrete,
            additive: false,
            base_scalar: None,
        }),
        1,
    )))
}

fn parse_animate(
    doc: &XmlDoc,
    id: NodeId,
    target_node: NodeId,
    vp: [f32; 2],
    current_color: [u8; 4],
) -> Result<Option<(TrackKind, usize)>, SvgError> {
    let Some(attr) = doc.attr(id, "attributeName") else {
        return Ok(None);
    };
    let Some(target) = AnimTarget::from_name(attr) else {
        return Ok(None);
    };
    let parse = |s: &str| target.parse_value(s, vp, 12.0, current_color);
    let base_val = doc
        .attr(target_node, target.attr_name())
        .and_then(parse)
        .or_else(|| target.default_value());
    let base_scalar = match base_val {
        Some(AnimValue::Scalar(v)) => Some(v),
        _ => None,
    };
    let Some(values) = parse_value_list(doc, id, parse, base_val.as_ref())? else {
        return Ok(None);
    };
    let calc_mode = CalcMode::parse(doc.attr(id, "calcMode"), CalcMode::Linear);
    let (key_times, easings) = build_key_times_and_easings(doc, id, &values, calc_mode);
    let additive = doc.attr(id, "additive").is_some_and(|s| s.trim() == "sum");
    let count = values.len();
    Ok(Some((
        TrackKind::Value(ValueTrack {
            target,
            values: values.into_boxed_slice(),
            key_times,
            easings,
            calc_mode,
            additive,
            base_scalar,
        }),
        count,
    )))
}

fn parse_animate_transform(
    doc: &XmlDoc,
    id: NodeId,
) -> Result<Option<(TrackKind, usize)>, SvgError> {
    let attr = doc.attr(id, "attributeName").map(str::trim);
    if attr != Some("transform") {
        return Ok(None);
    }
    let Some(kind) = TransformKind::parse(doc.attr(id, "type")) else {
        return Ok(None);
    };
    let parse = |s: &str| kind.parse_args(s).map(|a| AnimValue::SmilTf(kind, a));
    let base = AnimValue::SmilTf(kind, kind.identity_args());
    let Some(values) = parse_value_list(doc, id, parse, Some(&base))? else {
        return Ok(None);
    };
    let calc_mode = CalcMode::parse(doc.attr(id, "calcMode"), CalcMode::Linear);
    let (key_times, easings) = build_key_times_and_easings(doc, id, &values, calc_mode);
    let additive = doc.attr(id, "additive").is_some_and(|s| s.trim() == "sum");
    let count = values.len();
    Ok(Some((
        TrackKind::SmilTransform {
            values: values.into_boxed_slice(),
            key_times,
            easings,
            calc_mode,
            additive,
        },
        count,
    )))
}

fn parse_animate_motion(
    doc: &XmlDoc,
    defs: &DefsTable,
    id: NodeId,
) -> Result<Option<(TrackKind, usize)>, SvgError> {
    let motion_path = find_mpath_d(doc, defs, id)
        .or_else(|| doc.attr(id, "path"))
        .and_then(parse_path_d)
        .and_then(|p| MotionPath::from_path(&p))
        .or_else(|| parse_motion_coords(doc, id).and_then(|c| MotionPath::from_coords(&c)));
    let Some(path) = motion_path else {
        return Ok(None);
    };
    let rotate = match doc.attr(id, "rotate").map(str::trim) {
        Some("auto") => MotionRotate::Auto,
        Some("auto-reverse") => MotionRotate::AutoReverse,
        Some(raw) => MotionRotate::FixedRad(parse_angle_deg(raw).unwrap_or(0.0).to_radians()),
        None => MotionRotate::FixedRad(0.0),
    };
    let calc_mode = CalcMode::parse(doc.attr(id, "calcMode"), CalcMode::Paced);
    let raw_kp = doc.attr(id, "keyPoints").and_then(parse_unit_list);
    let (key_points, key_times, easings) = if let Some(kp) = raw_kp
        && !kp.is_empty()
    {
        if kp.len() > MAX_ANIM_KEYFRAMES {
            return Err(SvgError::new(format!(
                "SVG animation exceeds maximum keyframe count of {MAX_ANIM_KEYFRAMES}"
            )));
        }
        let kt = doc
            .attr(id, "keyTimes")
            .and_then(|s| parse_key_times(s, kp.len()))
            .unwrap_or_else(|| uniform_key_times(kp.len(), calc_mode == CalcMode::Discrete));
        let ea = parse_easings(doc.attr(id, "keySplines"), kp.len(), calc_mode);
        (kp.into_boxed_slice(), kt, ea)
    } else {
        let kt = doc
            .attr(id, "keyTimes")
            .and_then(|s| parse_key_times(s, 2))
            .unwrap_or_else(|| Box::new([0.0, 1.0]));
        let ea = parse_easings(doc.attr(id, "keySplines"), 2, calc_mode);
        (Box::from([0.0_f32, 1.0_f32]), kt, ea)
    };
    let count = key_points.len();
    Ok(Some((
        TrackKind::Motion(MotionTrack {
            path,
            key_points,
            key_times,
            easings,
            calc_mode,
            rotate,
        }),
        count,
    )))
}

fn find_mpath_d<'a>(doc: &'a XmlDoc, defs: &DefsTable, motion_node: NodeId) -> Option<&'a str> {
    for child in doc.children(motion_node) {
        if matches!(doc.element_tag(child), Some((NsKind::Svg, "mpath"))) {
            let href = doc.href(child)?;
            let id = href.trim().strip_prefix('#')?;
            let target = defs.get(id)?;
            if matches!(doc.element_tag(target), Some((NsKind::Svg, "path"))) {
                return doc.attr(target, "d");
            }
        }
    }
    None
}

fn parse_coord_pair(raw: &str) -> Option<(f32, f32)> {
    let mut cur = NumCursor::new(raw);
    let x = cur.next_f32()?;
    let y = cur.next_f32()?;
    cur.skip_sep();
    (cur.peek().is_none() && x.is_finite() && y.is_finite()).then_some((x, y))
}

fn parse_motion_coords(doc: &XmlDoc, id: NodeId) -> Option<Vec<(f32, f32)>> {
    if let Some(vals) = doc.attr(id, "values") {
        let mut out = Vec::new();
        for part in split_semi_trimmed(vals).take(MAX_ANIM_KEYFRAMES) {
            out.push(parse_coord_pair(part)?);
        }
        return (!out.is_empty()).then_some(out);
    }
    let from = doc.attr(id, "from").and_then(parse_coord_pair).unwrap_or((0.0, 0.0));
    if let Some(to) = doc.attr(id, "to").and_then(parse_coord_pair) {
        return Some(vec![from, to]);
    }
    if let Some((dx, dy)) = doc.attr(id, "by").and_then(parse_coord_pair) {
        return Some(vec![from, (from.0 + dx, from.1 + dy)]);
    }
    None
}

fn parse_value_list(
    doc: &XmlDoc,
    id: NodeId,
    parse: impl Fn(&str) -> Option<AnimValue>,
    base: Option<&AnimValue>,
) -> Result<Option<Vec<AnimValue>>, SvgError> {
    if let Some(raw_vals) = doc.attr(id, "values") {
        let mut out = Vec::new();
        for part in split_semi_trimmed(raw_vals) {
            if out.len() >= MAX_ANIM_KEYFRAMES {
                return Err(SvgError::new(format!(
                    "SVG animation exceeds maximum keyframe count of {MAX_ANIM_KEYFRAMES}"
                )));
            }
            let Some(v) = parse(part) else {
                return Ok(None);
            };
            out.push(v);
        }
        return Ok((!out.is_empty()).then_some(out));
    }
    let from = doc.attr(id, "from").and_then(&parse);
    if let Some(to_raw) = doc.attr(id, "to") {
        let Some(to) = parse(to_raw) else {
            return Ok(None);
        };
        if let Some(f) = from.or_else(|| base.cloned()) {
            return Ok(Some(vec![f, to]));
        }
        return Ok(Some(vec![to]));
    }
    if let Some(by_raw) = doc.attr(id, "by") {
        let Some(delta) = parse(by_raw) else {
            return Ok(None);
        };
        let Some(start) = from.or_else(|| base.cloned()) else {
            return Ok(None);
        };
        let Some(end) = start.add(&delta) else {
            return Ok(None);
        };
        return Ok(Some(vec![start, end]));
    }
    Ok(None)
}

fn build_key_times_and_easings(
    doc: &XmlDoc,
    id: NodeId,
    values: &[AnimValue],
    calc_mode: CalcMode,
) -> (Box<[f32]>, Box<[Easing]>) {
    let n = values.len();
    let key_times = if calc_mode == CalcMode::Paced && n >= 2 {
        paced_key_times(values)
    } else {
        doc.attr(id, "keyTimes")
            .and_then(|s| parse_key_times(s, n))
            .unwrap_or_else(|| uniform_key_times(n, calc_mode == CalcMode::Discrete))
    };
    let easings = parse_easings(doc.attr(id, "keySplines"), n, calc_mode);
    (key_times, easings)
}

fn paced_key_times(values: &[AnimValue]) -> Box<[f32]> {
    let n = values.len();
    let mut cum = Vec::with_capacity(n);
    cum.push(0.0f64);
    let mut total = 0.0f64;
    for pair in values.windows(2) {
        let d = pair[0].distance(&pair[1]);
        if d.is_finite() && d > 0.0 {
            total += d;
        }
        cum.push(total);
    }
    if !total.is_finite() || total <= 1e-12 {
        return uniform_key_times(n, false);
    }
    cum.into_iter()
        .map(|c| (c / total).clamp(0.0, 1.0) as f32)
        .collect::<Vec<_>>()
        .into_boxed_slice()
}

fn uniform_key_times(n: usize, discrete: bool) -> Box<[f32]> {
    if n <= 1 {
        return vec![0.0; n].into_boxed_slice();
    }
    let denom = if discrete { n as f32 } else { (n - 1) as f32 };
    (0..n)
        .map(|i| (i as f32 / denom).clamp(0.0, 1.0))
        .collect::<Vec<_>>()
        .into_boxed_slice()
}

fn parse_unit_list(raw: &str) -> Option<Vec<f32>> {
    let mut out = Vec::new();
    for part in split_semi_trimmed(raw) {
        if out.len() > MAX_ANIM_KEYFRAMES {
            return Some(out);
        }
        let v: f32 = part.parse().ok()?;
        if !v.is_finite() || !(0.0..=1.0).contains(&v) {
            return None;
        }
        out.push(v);
    }
    Some(out)
}

fn parse_key_times(raw: &str, expected: usize) -> Option<Box<[f32]>> {
    let vals = parse_unit_list(raw)?;
    if vals.len() != expected {
        return None;
    }
    if vals.windows(2).any(|w| w[1] < w[0]) {
        return None;
    }
    Some(vals.into_boxed_slice())
}

fn parse_easings(raw: Option<&str>, value_count: usize, calc_mode: CalcMode) -> Box<[Easing]> {
    let segs = value_count.saturating_sub(1);
    if segs == 0 || calc_mode != CalcMode::Spline {
        return Box::new([]);
    }
    let Some(raw) = raw else {
        return Box::new([]);
    };
    let mut out = Vec::with_capacity(segs);
    for part in split_semi_trimmed(raw) {
        if out.len() >= segs {
            return Box::new([]);
        }
        let Some(e) = Easing::parse_smil_spline(part) else {
            return Box::new([]);
        };
        out.push(e);
    }
    if out.len() == segs {
        out.into_boxed_slice()
    } else {
        Box::new([])
    }
}

fn split_semi_trimmed(raw: &str) -> impl Iterator<Item = &str> {
    let trimmed = raw.trim();
    let trimmed = trimmed.strip_suffix(';').unwrap_or(trimmed);
    trimmed.split(';').map(str::trim).filter(|s| !s.is_empty())
}
