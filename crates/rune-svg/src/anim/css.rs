//! Bounded CSS `@keyframes` parsing and `animation` / `animation-*` property resolution.

use std::collections::HashMap;

use crate::css::parse::{SheetBudget, visit_declarations};
use crate::css::{PropId, ResolvedProps, Stylesheet};
use crate::limits::{CompileBudget, SvgError};
use crate::xml::{NodeId, NsKind, XmlDoc};

use super::timing::{
    CalcMode, Direction, Easing, FillMode, RepeatCount, TimingSpec, parse_css_time,
    parse_repeat_count,
};
use super::value::{AnimTarget, AnimValue};
use super::{
    AnimTrack, MAX_ANIM_KEYFRAMES, MAX_ANIM_TOTAL_KEYFRAMES, MAX_ANIM_TRACKS,
    MAX_CSS_ANIMATIONS_PER_ELEM, MAX_CSS_KEYFRAMES_RULES, TrackKind, ValueTrack,
};

/// One parsed keyframe stop inside an `@keyframes` rule.
#[derive(Clone, Debug)]
pub(crate) struct KeyframeStop {
    pub(crate) offset: f32,
    pub(crate) easing: Option<Easing>,
    pub(crate) decls: Vec<(AnimTarget, Box<str>)>,
}

/// One parsed CSS `@keyframes` (or `@-webkit-keyframes`) rule.
#[derive(Clone, Debug)]
pub(crate) struct KeyframesRule {
    pub(crate) stops: Vec<KeyframeStop>,
}

impl KeyframesRule {
    pub(crate) fn estimated_bytes(&self) -> usize {
        let mut total = self.stops.capacity().saturating_mul(std::mem::size_of::<KeyframeStop>());
        for s in &self.stops {
            total = total.saturating_add(
                s.decls
                    .capacity()
                    .saturating_mul(std::mem::size_of::<(AnimTarget, Box<str>)>()),
            );
            for (_, v) in &s.decls {
                total = total.saturating_add(v.len());
            }
        }
        total
    }
}

/// Parses an `@keyframes` or `@-webkit-keyframes` slice (starting at `@`, ending after its `}`)
/// into `out` if the `@`-rule matches. Non-keyframes `@`-rules return `Ok(())` immediately.
pub(crate) fn try_parse_keyframes_at_rule(
    raw: &str,
    out: &mut HashMap<Box<str>, KeyframesRule>,
    budget: &mut SheetBudget,
) -> Result<(), SvgError> {
    let Some(rest) = strip_keyframes_prefix(raw) else {
        return Ok(());
    };
    let Some(open) = rest.find('{') else {
        return Ok(());
    };
    let name = unquote(rest[..open].trim());
    if name.is_empty() || name.eq_ignore_ascii_case("none") {
        return Ok(());
    }
    if !out.contains_key(name) && out.len() >= MAX_CSS_KEYFRAMES_RULES {
        return Err(SvgError::new(format!(
            "SVG CSS exceeds maximum @keyframes rule count of {MAX_CSS_KEYFRAMES_RULES}"
        )));
    }
    let after_open = &rest[open + 1..];
    let body = after_open
        .rfind('}')
        .map_or(after_open, |close| &after_open[..close]);

    let mut stops = Vec::new();
    let bytes = body.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let sel_start = i;
        while i < bytes.len() && bytes[i] != b'{' && bytes[i] != b'}' {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        if bytes[i] == b'}' {
            i += 1;
            continue;
        }
        let sel_list = &body[sel_start..i];
        i += 1; // '{'
        let blk_start = i;
        let mut depth = 1usize;
        while i < bytes.len() && depth > 0 {
            match bytes[i] {
                b'"' | b'\'' => {
                    let q = bytes[i];
                    i += 1;
                    while i < bytes.len() {
                        if bytes[i] == b'\\' {
                            i = (i + 2).min(bytes.len());
                        } else if bytes[i] == q {
                            i += 1;
                            break;
                        } else {
                            i += 1;
                        }
                    }
                }
                b'{' => {
                    depth += 1;
                    i += 1;
                }
                b'}' => {
                    depth -= 1;
                    i += 1;
                }
                _ => i += 1,
            }
        }
        let blk_end = if depth == 0 { i - 1 } else { i };
        let blk = &body[blk_start..blk_end];

        let mut easing = None;
        let mut decls = Vec::new();
        visit_declarations(blk, false, budget, |prop, val, important| {
            // CSS Animations Level 1 §3: `!important` declarations inside `@keyframes` are ignored.
            if important {
                return;
            }
            if prop.eq_ignore_ascii_case("animation-timing-function") {
                if let Some(e) = Easing::parse_css(val) {
                    easing = Some(e);
                }
            } else if let Some(target) = AnimTarget::from_name(prop) {
                decls.push((target, Box::from(val)));
            }
        })?;
        if decls.is_empty() && easing.is_none() {
            continue;
        }
        for raw_sel in sel_list.split(',') {
            let Some(offset) = parse_keyframe_selector(raw_sel) else {
                continue;
            };
            if stops.len() >= MAX_ANIM_KEYFRAMES {
                return Err(SvgError::new(format!(
                    "SVG CSS @keyframes exceeds maximum stop count of {MAX_ANIM_KEYFRAMES}"
                )));
            }
            stops.push(KeyframeStop {
                offset,
                easing,
                decls: decls.clone(),
            });
        }
    }
    stops.sort_by(|a, b| a.offset.total_cmp(&b.offset));
    out.insert(Box::from(name), KeyframesRule { stops });
    Ok(())
}

fn strip_keyframes_prefix(raw: &str) -> Option<&str> {
    for prefix in ["@keyframes", "@-webkit-keyframes"] {
        if raw.len() > prefix.len()
            && raw.is_char_boundary(prefix.len())
            && raw[..prefix.len()].eq_ignore_ascii_case(prefix)
            && raw.as_bytes()[prefix.len()].is_ascii_whitespace()
        {
            return Some(&raw[prefix.len()..]);
        }
    }
    None
}

fn parse_keyframe_selector(raw: &str) -> Option<f32> {
    let s = raw.trim();
    if s.eq_ignore_ascii_case("from") {
        Some(0.0)
    } else if s.eq_ignore_ascii_case("to") {
        Some(1.0)
    } else if let Some(pct) = s.strip_suffix('%') {
        let v: f32 = pct.trim().parse().ok()?;
        (v.is_finite() && (0.0..=100.0).contains(&v)).then_some(v * 0.01)
    } else {
        None
    }
}

fn unquote(s: &str) -> &str {
    if s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')))
    {
        &s[1..s.len() - 1]
    } else {
        s
    }
}

#[derive(Clone, Debug)]
struct CssAnimSpec {
    name: Box<str>,
    duration: f64,
    delay: f64,
    easing: Easing,
    iterations: RepeatCount,
    direction: Direction,
    fill_mode: FillMode,
    paused: bool,
}

impl Default for CssAnimSpec {
    fn default() -> Self {
        Self {
            name: Box::from(""),
            duration: 0.0,
            delay: 0.0,
            easing: Easing::EASE,
            iterations: RepeatCount::Finite(1.0),
            direction: Direction::Normal,
            fill_mode: FillMode::None,
            paused: false,
        }
    }
}

const ANIM_TRIGGER_MASK: u64 = PropId::Animation.bit() | PropId::AnimationName.bit();

/// Iteratively walks `doc` to resolve CSS `animation` / `animation-*` properties against
/// `sheet.keyframes`, appending [`AnimTrack`]s in document order.
pub(crate) fn collect_css_tracks(
    doc: &XmlDoc,
    sheet: &Stylesheet,
    vp: [f32; 2],
    current_color: [u8; 4],
    base_budget: &CompileBudget,
    tracks: &mut Vec<AnimTrack>,
    total_keyframes: &mut usize,
) -> Result<(), SvgError> {
    if sheet.keyframes.is_empty() {
        return Ok(());
    }
    // Bound discovery against the caller's CSS/inline-style ceilings without double-charging the
    // subsequent base compilation pass.
    let mut budget = base_budget.clone();
    let mut props = ResolvedProps::new();
    let mut ancestors: Vec<NodeId> = Vec::new();
    let mut stack: Vec<(NodeId, bool)> = vec![(doc.root, true)];

    while let Some((node, enter)) = stack.pop() {
        if !enter {
            ancestors.pop();
            continue;
        }
        let Some((NsKind::Svg, tag)) = doc.element_tag(node) else {
            continue;
        };
        if matches!(tag, "style" | "script" | "title" | "desc" | "metadata") {
            continue;
        }
        ancestors.push(node);
        stack.push((node, false));

        sheet.resolve_props_into(doc, &ancestors, &mut budget, &mut props)?;
        if props.mask() & ANIM_TRIGGER_MASK != 0 {
            let specs = parse_element_animations(&props);
            for spec in specs {
                if spec.name.is_empty() || spec.name.eq_ignore_ascii_case("none") {
                    continue;
                }
                let Some(rule) = sheet.keyframes.get(spec.name.as_ref()) else {
                    continue;
                };
                emit_rule_tracks(
                    doc,
                    node,
                    &props,
                    &spec,
                    rule,
                    vp,
                    current_color,
                    tracks,
                    total_keyframes,
                )?;
            }
        }

        // Push children in reverse so traversal runs in document order.
        let mut cur = doc.node(node).last_child;
        while let Some(cid) = cur {
            stack.push((cid, true));
            cur = doc.node(cid).prev_sibling;
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn emit_rule_tracks(
    doc: &XmlDoc,
    node: NodeId,
    props: &ResolvedProps<'_>,
    spec: &CssAnimSpec,
    rule: &KeyframesRule,
    vp: [f32; 2],
    current_color: [u8; 4],
    tracks: &mut Vec<AnimTrack>,
    total_keyframes: &mut usize,
) -> Result<(), SvgError> {
    let mut targets: Vec<AnimTarget> = Vec::new();
    for stop in &rule.stops {
        for &(t, _) in &stop.decls {
            if !targets.contains(&t) {
                targets.push(t);
            }
        }
    }
    let timing = TimingSpec {
        begins: Box::new([spec.delay]),
        dur: Some(spec.duration),
        end: None,
        repeat_count: spec.iterations,
        repeat_dur: None,
        fill: spec.fill_mode,
        direction: spec.direction,
        paused: spec.paused,
    };
    let font_size = props
        .get(PropId::FontSize)
        .and_then(crate::xml::Length::parse)
        .map_or(12.0, |l| l.resolve(12.0, 12.0));

    for target in targets {
        let mut pts: Vec<(f32, AnimValue, Easing)> = Vec::new();
        for stop in &rule.stops {
            let mut found: Option<&str> = None;
            for &(t, ref raw) in &stop.decls {
                if t == target {
                    found = Some(raw.as_ref());
                }
            }
            let Some(raw) = found else { continue };
            let Some(val) = target.parse_value(raw, vp, font_size, current_color) else {
                continue;
            };
            let easing = stop.easing.unwrap_or(spec.easing);
            if let Some(last) = pts.last_mut()
                && (last.0 - stop.offset).abs() < 1e-6
            {
                *last = (stop.offset, val, easing);
            } else {
                pts.push((stop.offset, val, easing));
            }
        }
        if pts.is_empty() {
            continue;
        }
        // Synthesize omitted 0% / 100% keyframes from the element's base value.
        let need_start = pts[0].0 > 1e-6;
        let need_end = pts[pts.len() - 1].0 < 1.0 - 1e-6;
        if need_start || need_end {
            let base = resolve_base_value(doc, node, props, target, vp, font_size, current_color);
            if let Some(b) = base {
                if need_start {
                    pts.insert(0, (0.0, b.clone(), spec.easing));
                }
                if need_end {
                    pts.push((1.0, b, spec.easing));
                }
            }
        }
        if pts.len() > MAX_ANIM_KEYFRAMES + 2 {
            pts.truncate(MAX_ANIM_KEYFRAMES);
        }
        if tracks.len() >= MAX_ANIM_TRACKS {
            return Err(SvgError::new(format!(
                "SVG exceeds maximum animation track count of {MAX_ANIM_TRACKS}"
            )));
        }
        *total_keyframes = total_keyframes.saturating_add(pts.len());
        if *total_keyframes > MAX_ANIM_TOTAL_KEYFRAMES {
            return Err(SvgError::new(format!(
                "SVG exceeds maximum total animation keyframe count of {MAX_ANIM_TOTAL_KEYFRAMES}"
            )));
        }
        let segs = pts.len().saturating_sub(1);
        let mut key_times = Vec::with_capacity(pts.len());
        let mut values = Vec::with_capacity(pts.len());
        let mut easings = Vec::with_capacity(segs);
        for (i, (off, val, ea)) in pts.into_iter().enumerate() {
            key_times.push(off);
            values.push(val);
            if i < segs {
                easings.push(ea);
            }
        }
        tracks.push(AnimTrack {
            node,
            timing: timing.clone(),
            kind: TrackKind::Value(ValueTrack {
                target,
                values: values.into_boxed_slice(),
                key_times: key_times.into_boxed_slice(),
                easings: easings.into_boxed_slice(),
                calc_mode: CalcMode::Linear,
                additive: false,
                base_scalar: None,
            }),
        });
    }
    Ok(())
}

fn resolve_base_value(
    doc: &XmlDoc,
    node: NodeId,
    props: &ResolvedProps<'_>,
    target: AnimTarget,
    vp: [f32; 2],
    font_size: f32,
    current_color: [u8; 4],
) -> Option<AnimValue> {
    let raw = PropId::from_name(target.attr_name())
        .and_then(|pid| props.get(pid))
        .or_else(|| doc.attr(node, target.attr_name()));
    raw.and_then(|r| target.parse_value(r, vp, font_size, current_color))
        .or_else(|| target.default_value())
}

fn parse_element_animations(props: &ResolvedProps<'_>) -> Vec<CssAnimSpec> {
    let mut specs: Vec<CssAnimSpec> = Vec::new();
    if let Some(shorthand) = props.get(PropId::Animation) {
        for item in split_top_level_commas(shorthand).take(MAX_CSS_ANIMATIONS_PER_ELEM) {
            specs.push(parse_shorthand_item(item));
        }
    }
    if let Some(names) = props.get(PropId::AnimationName) {
        let list: Vec<&str> = split_top_level_commas(names)
            .take(MAX_CSS_ANIMATIONS_PER_ELEM)
            .map(|s| unquote(s.trim()))
            .collect();
        if specs.is_empty() {
            specs = list
                .into_iter()
                .map(|n| CssAnimSpec {
                    name: Box::from(n),
                    ..CssAnimSpec::default()
                })
                .collect();
        } else {
            specs.resize_with(list.len(), CssAnimSpec::default);
            for (spec, n) in specs.iter_mut().zip(list) {
                spec.name = Box::from(n);
            }
        }
    }
    if specs.is_empty() {
        return specs;
    }
    apply_longhand(props, PropId::AnimationDuration, &mut specs, |s, v| {
        if let Some(t) = parse_css_time(v, false) {
            s.duration = t;
        }
    });
    apply_longhand(props, PropId::AnimationDelay, &mut specs, |s, v| {
        if let Some(t) = parse_css_time(v, true) {
            s.delay = t;
        }
    });
    apply_longhand(props, PropId::AnimationTimingFunction, &mut specs, |s, v| {
        if let Some(e) = Easing::parse_css(v) {
            s.easing = e;
        }
    });
    apply_longhand(props, PropId::AnimationIterationCount, &mut specs, |s, v| {
        if let Some(rc) = parse_repeat_count(v, true) {
            s.iterations = rc;
        }
    });
    apply_longhand(props, PropId::AnimationDirection, &mut specs, |s, v| {
        if let Some(d) = parse_direction(v) {
            s.direction = d;
        }
    });
    apply_longhand(props, PropId::AnimationFillMode, &mut specs, |s, v| {
        if let Some(f) = parse_fill_mode(v) {
            s.fill_mode = f;
        }
    });
    apply_longhand(props, PropId::AnimationPlayState, &mut specs, |s, v| {
        if let Some(p) = parse_play_state(v) {
            s.paused = p;
        }
    });
    specs
}

fn apply_longhand(
    props: &ResolvedProps<'_>,
    id: PropId,
    specs: &mut [CssAnimSpec],
    mut apply: impl FnMut(&mut CssAnimSpec, &str),
) {
    let Some(raw) = props.get(id) else { return };
    let items: Vec<&str> = split_top_level_commas(raw)
        .take(MAX_CSS_ANIMATIONS_PER_ELEM)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if items.is_empty() {
        return;
    }
    for (i, spec) in specs.iter_mut().enumerate() {
        apply(spec, items[i % items.len()]);
    }
}

fn parse_shorthand_item(raw: &str) -> CssAnimSpec {
    let mut spec = CssAnimSpec::default();
    let mut seen_dur = false;
    let mut seen_delay = false;
    let mut seen_easing = false;
    let mut seen_iter = false;
    let mut seen_dir = false;
    let mut seen_fill = false;
    let mut seen_play = false;
    let mut seen_name = false;

    for tok in split_top_level_ws(raw) {
        if !seen_dur && let Some(t) = parse_css_time(tok, false) {
            spec.duration = t;
            seen_dur = true;
        } else if seen_dur && !seen_delay && let Some(t) = parse_css_time(tok, true) {
            spec.delay = t;
            seen_delay = true;
        } else if !seen_easing && let Some(e) = Easing::parse_css(tok) {
            spec.easing = e;
            seen_easing = true;
        } else if !seen_iter && let Some(rc) = parse_repeat_count(tok, true) {
            spec.iterations = rc;
            seen_iter = true;
        } else if !seen_dir && let Some(d) = parse_direction(tok) {
            spec.direction = d;
            seen_dir = true;
        } else if !seen_fill && let Some(f) = parse_fill_mode(tok) {
            spec.fill_mode = f;
            seen_fill = true;
        } else if !seen_play && let Some(p) = parse_play_state(tok) {
            spec.paused = p;
            seen_play = true;
        } else if !seen_name {
            spec.name = Box::from(unquote(tok));
            seen_name = true;
        }
    }
    spec
}

fn parse_direction(raw: &str) -> Option<Direction> {
    let s = raw.trim();
    if s.eq_ignore_ascii_case("normal") {
        Some(Direction::Normal)
    } else if s.eq_ignore_ascii_case("reverse") {
        Some(Direction::Reverse)
    } else if s.eq_ignore_ascii_case("alternate") {
        Some(Direction::Alternate)
    } else if s.eq_ignore_ascii_case("alternate-reverse") {
        Some(Direction::AlternateReverse)
    } else {
        None
    }
}

fn parse_fill_mode(raw: &str) -> Option<FillMode> {
    let s = raw.trim();
    if s.eq_ignore_ascii_case("none") {
        Some(FillMode::None)
    } else if s.eq_ignore_ascii_case("forwards") {
        Some(FillMode::Forwards)
    } else if s.eq_ignore_ascii_case("backwards") {
        Some(FillMode::Backwards)
    } else if s.eq_ignore_ascii_case("both") {
        Some(FillMode::Both)
    } else {
        None
    }
}

fn parse_play_state(raw: &str) -> Option<bool> {
    let s = raw.trim();
    if s.eq_ignore_ascii_case("paused") {
        Some(true)
    } else if s.eq_ignore_ascii_case("running") {
        Some(false)
    } else {
        None
    }
}

fn split_top_level_commas(s: &str) -> impl Iterator<Item = &str> {
    let mut parts = Vec::new();
    let bytes = s.as_bytes();
    let mut start = 0usize;
    let mut paren = 0usize;
    let mut quote = 0u8;
    for (i, &b) in bytes.iter().enumerate() {
        if quote != 0 {
            if b == quote && (i == 0 || bytes[i - 1] != b'\\') {
                quote = 0;
            }
        } else {
            match b {
                b'"' | b'\'' => quote = b,
                b'(' => paren += 1,
                b')' => paren = paren.saturating_sub(1),
                b',' if paren == 0 => {
                    parts.push(&s[start..i]);
                    start = i + 1;
                }
                _ => {}
            }
        }
    }
    parts.push(&s[start..]);
    parts.into_iter()
}

fn split_top_level_ws(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = s.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let start = i;
        let mut paren = 0usize;
        let mut quote = 0u8;
        while i < bytes.len() {
            let b = bytes[i];
            if quote != 0 {
                if b == quote && bytes[i - 1] != b'\\' {
                    quote = 0;
                }
            } else if b == b'"' || b == b'\'' {
                quote = b;
            } else if b == b'(' {
                paren += 1;
            } else if b == b')' {
                paren = paren.saturating_sub(1);
            } else if b.is_ascii_whitespace() && paren == 0 {
                break;
            }
            i += 1;
        }
        out.push(&s[start..i]);
    }
    out
}
