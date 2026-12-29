//! Pure coordinate scaling, alignment, and per-run style resolution for [`SubtitleOverlay`](super::SubtitleOverlay).

use std::ops::Range;

use rune::{
    Align, Color, Shadow, Span, SpanStyle, SubtitleAlign, SubtitleBorderStyle, SubtitleCue,
    SubtitleMargins, SubtitleRun, SubtitleStyle, TextShadow, TextStroke,
};

use super::SubtitleOverlayStyle;

/// Default ASS fallback font size in script `PlayRes` units when `font_size` is `None`.
const ASS_DEFAULT_FONT_SIZE: f32 = 20.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HAlign {
    Left,
    Center,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum VAlign {
    Top,
    Middle,
    Bottom,
}

pub(super) fn split_align(align: SubtitleAlign) -> (HAlign, VAlign) {
    match align {
        SubtitleAlign::BottomLeft => (HAlign::Left, VAlign::Bottom),
        SubtitleAlign::BottomCenter => (HAlign::Center, VAlign::Bottom),
        SubtitleAlign::BottomRight => (HAlign::Right, VAlign::Bottom),
        SubtitleAlign::MiddleLeft => (HAlign::Left, VAlign::Middle),
        SubtitleAlign::MiddleCenter => (HAlign::Center, VAlign::Middle),
        SubtitleAlign::MiddleRight => (HAlign::Right, VAlign::Middle),
        SubtitleAlign::TopLeft => (HAlign::Left, VAlign::Top),
        SubtitleAlign::TopCenter => (HAlign::Center, VAlign::Top),
        SubtitleAlign::TopRight => (HAlign::Right, VAlign::Top),
    }
}

pub(super) fn align_origin(h: HAlign, v: VAlign) -> (f32, f32) {
    let ox = match h {
        HAlign::Left => 0.0,
        HAlign::Center => 0.5,
        HAlign::Right => 1.0,
    };
    let oy = match v {
        VAlign::Top => 0.0,
        VAlign::Middle => 0.5,
        VAlign::Bottom => 1.0,
    };
    (ox, oy)
}

pub(super) fn text_align(h: HAlign) -> Align {
    match h {
        HAlign::Left => Align::Start,
        HAlign::Center => Align::Center,
        HAlign::Right => Align::End,
    }
}

#[inline]
pub(super) fn sanitize_dim(v: f32) -> f32 {
    if v.is_finite() && v > 0.0 { v } else { 0.0 }
}

/// Returns indices into `cues` stably ordered by `(layer, start, order)`.
pub(super) fn sort_cue_indices(cues: &[SubtitleCue]) -> Vec<usize> {
    let mut idx: Vec<usize> = (0..cues.len()).collect();
    idx.sort_by(|&a, &b| {
        let (ca, cb) = (&cues[a], &cues[b]);
        let sa = if ca.start.is_finite() { ca.start } else { 0.0 };
        let sb = if cb.start.is_finite() { cb.start } else { 0.0 };
        ca.layer.cmp(&cb.layer).then_with(|| sa.total_cmp(&sb)).then_with(|| ca.order.cmp(&cb.order))
    });
    idx
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct CueScale {
    pub(super) has_play_res: bool,
    pub(super) sx: f32,
    pub(super) sy: f32,
    /// Vertical scale used for font size, outline, shadow, blur, and letter spacing (ASS rule).
    pub(super) unit: f32,
}

pub(super) fn resolve_scale(
    cue_play_res: Option<(u32, u32)>,
    default_play_res: Option<(u32, u32)>,
    viewport: [f32; 2],
) -> CueScale {
    if let Some((rx, ry)) = cue_play_res.or(default_play_res).filter(|&(w, h)| w > 0 && h > 0) {
        let sx = viewport[0] / rx as f32;
        let sy = viewport[1] / ry as f32;
        CueScale { has_play_res: true, sx, sy, unit: sy }
    } else {
        CueScale { has_play_res: false, sx: 1.0, sy: 1.0, unit: 1.0 }
    }
}

/// Computes the top-left `(left, top)` of a `viewport`-sized flex anchor box so a child aligned
/// with `(h, v)` places its anchor point directly on `(ax, ay)`.
pub(super) fn anchor_box_origin(ax: f32, ay: f32, viewport: [f32; 2], h: HAlign, v: VAlign) -> (f32, f32) {
    let (ox, oy) = align_origin(h, v);
    (ax - viewport[0] * ox, ay - viewport[1] * oy)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ResolvedMargins {
    pub(super) left: f32,
    pub(super) right: f32,
    pub(super) vertical: f32,
}

pub(super) fn resolve_margins(
    margins: SubtitleMargins,
    scale: CueScale,
    viewport: [f32; 2],
    margin_scale: f32,
) -> ResolvedMargins {
    let (mut left, mut right, vertical) =
        if !scale.has_play_res && margins == SubtitleMargins::default() {
            let h = (viewport[0] * 0.05).max(8.0) * margin_scale;
            let v = (viewport[1] * 0.06).max(12.0) * margin_scale;
            (h, h, v)
        } else {
            (
                (margins.left.max(0) as f32) * scale.sx * margin_scale,
                (margins.right.max(0) as f32) * scale.sx * margin_scale,
                (margins.vertical.max(0) as f32) * scale.sy * margin_scale,
            )
        };
    let max_h = (viewport[0] - 1.0).max(0.0);
    if left + right > max_h && left + right > 0.0 {
        let k = max_h / (left + right);
        left *= k;
        right *= k;
    }
    ResolvedMargins { left, right, vertical: vertical.min((viewport[1] - 1.0).max(0.0)) }
}

fn resolve_font_size(
    style: &SubtitleStyle,
    scale: CueScale,
    viewport_h: f32,
    cfg: &SubtitleOverlayStyle,
) -> f32 {
    let raw = match style.font_size.filter(|&s| s.is_finite() && s > 0.0) {
        Some(sz) => sz * scale.unit,
        None if scale.has_play_res => ASS_DEFAULT_FONT_SIZE * scale.unit,
        None => cfg.default_font_size.unwrap_or_else(|| (viewport_h * 0.05).clamp(12.0, 48.0)),
    };
    (raw * cfg.font_scale).max(1.0)
}

fn resolve_weight(style: &SubtitleStyle) -> f32 {
    match style.font_weight {
        Some(w) if w > 0 => f32::from(w).clamp(100.0, 900.0),
        _ if style.bold => 700.0,
        _ => 400.0,
    }
}

fn resolve_spacing(style: &SubtitleStyle, scale: CueScale) -> f32 {
    if style.spacing.is_finite() { style.spacing * scale.unit } else { 0.0 }
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct CueBackdrop {
    pub(super) color: Color,
    pub(super) pad_x: f32,
    pub(super) pad_y: f32,
    pub(super) rounded: bool,
    pub(super) shadow: Option<Shadow>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct ResolvedCue {
    pub(super) content: String,
    pub(super) alignment: SubtitleAlign,
    pub(super) anchor: Option<(f32, f32)>,
    pub(super) margins: ResolvedMargins,
    pub(super) alpha: f32,
    pub(super) base_size: f32,
    pub(super) base_weight: f32,
    pub(super) base_italic: bool,
    pub(super) base_spacing: f32,
    pub(super) base_color: Color,
    pub(super) spans: Vec<Span>,
    pub(super) span_styles: Vec<SpanStyle>,
    pub(super) strikes: Vec<(usize, usize, Option<Color>)>,
    pub(super) uniform_stroke: Option<TextStroke>,
    pub(super) stroke_ranges: Vec<(Range<usize>, TextStroke)>,
    pub(super) uniform_shadow: Option<TextShadow>,
    pub(super) shadow_ranges: Vec<(Range<usize>, TextShadow)>,
    pub(super) backdrop: Option<CueBackdrop>,
    pub(super) rotate_rad: f32,
    pub(super) scale_xy: (f32, f32),
    pub(super) blur_sigma: f32,
}

pub(super) fn resolve_cue(
    cue: &SubtitleCue,
    time_secs: f64,
    viewport: [f32; 2],
    cfg: &SubtitleOverlayStyle,
) -> Option<ResolvedCue> {
    let duration = if cue.start.is_finite() && cue.end.is_finite() && cue.end > cue.start {
        cue.end - cue.start
    } else {
        0.0
    };
    let elapsed = if time_secs.is_finite() && cue.start.is_finite() {
        time_secs - cue.start
    } else {
        0.0
    };
    let fade = cue.fade.map_or(1.0, |f| f.opacity_at(elapsed, duration));
    let alpha = (fade * cfg.opacity).clamp(0.0, 1.0);
    if alpha <= 0.0 {
        return None;
    }

    let scale = resolve_scale(cue.play_res, cfg.default_play_res, viewport);
    let anchor = match cue.position {
        Some(pos) => {
            let (px, py) = pos.at(elapsed, duration);
            let (ax, ay) = (px * scale.sx, py * scale.sy);
            if !ax.is_finite() || !ay.is_finite() {
                return None;
            }
            Some((ax, ay))
        }
        None => None,
    };

    let fallback_run;
    let runs: &[SubtitleRun] = if cue.runs.is_empty() && !cue.text.is_empty() {
        let mut r = SubtitleRun::default();
        r.text.clone_from(&cue.text);
        r.style = cue.style.clone();
        fallback_run = [r];
        &fallback_run
    } else {
        &cue.runs
    };

    let first_style = runs.iter().find(|r| !r.text.is_empty()).map_or(&cue.style, |r| &r.style);
    let opaque_box = matches!(first_style.border_style, SubtitleBorderStyle::OpaqueBox);
    let base_size = resolve_font_size(first_style, scale, viewport[1], cfg);
    let base_weight = resolve_weight(first_style);
    let base_spacing = resolve_spacing(first_style, scale);
    let base_color = cfg.primary_color.unwrap_or(first_style.primary_color);
    let all_italic = runs.iter().filter(|r| !r.text.is_empty()).all(|r| r.style.italic);

    let elapsed_ms = elapsed * 1000.0;
    let mut karaoke_cursor_ms = 0.0_f64;
    let mut content = String::new();
    let mut spans = Vec::new();
    let mut span_styles = Vec::new();
    let mut strikes = Vec::new();
    let mut run_strokes: Vec<(Range<usize>, Option<TextStroke>)> = Vec::new();
    let mut run_shadows: Vec<(Range<usize>, Option<TextShadow>)> = Vec::new();

    for run in runs {
        let karaoke_active = match run.karaoke_ms {
            Some(dur_ms) => {
                let start_ms = karaoke_cursor_ms;
                karaoke_cursor_ms += f64::from(dur_ms);
                elapsed_ms >= start_ms
            }
            None => true,
        };
        if run.text.is_empty() {
            continue;
        }
        let start = content.len();
        content.push_str(&run.text);
        let end = content.len();
        let rs = &run.style;

        let primary = cfg.primary_color.unwrap_or(rs.primary_color);
        let fill_color = if karaoke_active { primary } else { rs.secondary_color };
        let run_size = resolve_font_size(rs, scale, viewport[1], cfg);
        let run_weight = resolve_weight(rs);
        let run_italic = !all_italic && rs.italic;
        let run_underline = rs.underline.then_some(fill_color);

        if fill_color != base_color
            || (run_size - base_size).abs() > 0.01
            || (run_weight - base_weight).abs() > 0.5
            || run_italic
            || run_underline.is_some()
        {
            let mut sp = Span::new(start, end);
            if fill_color != base_color {
                sp.color = Some(fill_color);
            }
            if (run_size - base_size).abs() > 0.01 {
                sp.size = Some(run_size);
            }
            if (run_weight - base_weight).abs() > 0.5 {
                sp.weight = Some(run_weight);
            }
            sp.italic = run_italic;
            sp.underline = run_underline;
            spans.push(sp);
        }

        if rs.strikeout {
            strikes.push((start, end, Some(fill_color)));
        }

        let family = cfg.font_family.as_deref().or_else(|| {
            let trimmed = rs.font_name.trim();
            (!trimmed.is_empty()).then_some(trimmed)
        });
        let run_spacing = resolve_spacing(rs, scale);
        let diff_spacing = (run_spacing - base_spacing).abs() > 0.001;
        if family.is_some() || diff_spacing {
            let mut ss = SpanStyle::new(start, end);
            if let Some(fam) = family {
                ss = ss.family(fam);
            }
            if diff_spacing {
                ss = ss.letter_spacing(run_spacing);
            }
            span_styles.push(ss);
        }

        if !opaque_box && !matches!(rs.border_style, SubtitleBorderStyle::OpaqueBox) {
            let ow = if rs.outline.is_finite() { (rs.outline * scale.unit * cfg.outline_scale).max(0.0) } else { 0.0 };
            let oc = cfg.outline_color.unwrap_or(rs.outline_color);
            let st = (ow > 0.0 && oc.a > 0.0).then_some(TextStroke::new(ow, oc));
            run_strokes.push((start..end, st));

            let sd = if rs.shadow.is_finite() { (rs.shadow * scale.unit * cfg.shadow_scale).max(0.0) } else { 0.0 };
            let blur_r = if rs.blur.is_finite() && rs.blur > 0.0 { rs.blur * scale.unit * 2.0 } else { 0.0 };
            let sh = (sd > 0.0 && rs.back_color.a > 0.0)
                .then_some(TextShadow::new(sd, sd, blur_r, rs.back_color));
            run_shadows.push((start..end, sh));
        } else {
            run_strokes.push((start..end, None));
            run_shadows.push((start..end, None));
        }
    }

    if content.is_empty() {
        return None;
    }

    let (uniform_stroke, stroke_ranges) = collapse_uniform(run_strokes);
    let (uniform_shadow, shadow_ranges) = collapse_uniform(run_shadows);
    let has_any_fx = uniform_stroke.is_some()
        || !stroke_ranges.is_empty()
        || uniform_shadow.is_some()
        || !shadow_ranges.is_empty();

    let backdrop = resolve_backdrop(first_style, opaque_box, scale, has_any_fx, cfg);
    let rotate_rad = if first_style.angle.is_finite() && first_style.angle != 0.0 {
        // ASS `\frz` rotates counter-clockwise in degrees; `El::rotate` is clockwise in radians.
        -first_style.angle.to_radians()
    } else {
        0.0
    };
    let sx_pct = if first_style.scale_x.is_finite() && first_style.scale_x > 0.0 {
        first_style.scale_x / 100.0
    } else {
        1.0
    };
    let sy_pct = if first_style.scale_y.is_finite() && first_style.scale_y > 0.0 {
        first_style.scale_y / 100.0
    } else {
        1.0
    };
    let blur_sigma = if !opaque_box
        && uniform_stroke.is_none()
        && stroke_ranges.is_empty()
        && first_style.blur.is_finite()
        && first_style.blur > 0.0
    {
        (first_style.blur * scale.unit).min(16.0)
    } else {
        0.0
    };

    Some(ResolvedCue {
        content,
        alignment: cue.alignment,
        anchor,
        margins: resolve_margins(cue.margins, scale, viewport, cfg.margin_scale),
        alpha,
        base_size,
        base_weight,
        base_italic: all_italic,
        base_spacing,
        base_color,
        spans,
        span_styles,
        strikes,
        uniform_stroke,
        stroke_ranges,
        uniform_shadow,
        shadow_ranges,
        backdrop,
        rotate_rad,
        scale_xy: (sx_pct, sy_pct),
        blur_sigma,
    })
}

fn collapse_uniform<T: Copy + PartialEq>(
    items: Vec<(Range<usize>, Option<T>)>,
) -> (Option<T>, Vec<(Range<usize>, T)>) {
    let Some(&(_, first)) = items.first() else {
        return (None, Vec::new());
    };
    if items.iter().all(|&(_, v)| v == first) {
        (first, Vec::new())
    } else {
        let ranges = items.into_iter().filter_map(|(r, v)| v.map(|val| (r, val))).collect();
        (None, ranges)
    }
}

fn resolve_backdrop(
    style: &SubtitleStyle,
    opaque_box: bool,
    scale: CueScale,
    has_any_fx: bool,
    cfg: &SubtitleOverlayStyle,
) -> Option<CueBackdrop> {
    if let Some(bg) = cfg.background.filter(|c| c.a > 0.0) {
        return Some(CueBackdrop { color: bg, pad_x: 8.0, pad_y: 3.0, rounded: true, shadow: None });
    }
    if opaque_box {
        let oc = cfg.outline_color.unwrap_or(style.outline_color);
        let color = if oc.a > 0.0 { oc } else { style.back_color };
        if color.a <= 0.0 {
            return None;
        }
        let pad = if style.outline.is_finite() {
            (style.outline * scale.unit * cfg.outline_scale).clamp(2.0, 24.0)
        } else {
            2.0
        };
        let sd = if style.shadow.is_finite() {
            (style.shadow * scale.unit * cfg.shadow_scale).max(0.0)
        } else {
            0.0
        };
        let blur = if style.blur.is_finite() && style.blur > 0.0 { style.blur * scale.unit * 2.0 } else { 0.0 };
        let shadow = (sd > 0.0 && style.back_color.a > 0.0).then_some(Shadow {
            x: sd,
            y: sd,
            blur,
            spread: 0.0,
            color: style.back_color,
            inset: false,
        });
        return Some(CueBackdrop {
            color,
            pad_x: pad.max(4.0),
            pad_y: pad.max(2.0),
            rounded: false,
            shadow,
        });
    }
    if !scale.has_play_res && !has_any_fx {
        return cfg.plain_background.filter(|c| c.a > 0.0).map(|color| CueBackdrop {
            color,
            pad_x: 8.0,
            pad_y: 3.0,
            rounded: true,
            shadow: None,
        });
    }
    None
}
