//! Pure-Rust, zero-dependency ASS (v4+) and SSA (v4) subtitle parser and interval-indexed cue
//! table.
//!
//! Supports `[Script Info]` (`PlayResX`, `PlayResY`, `WrapStyle`), `[V4+ Styles]` and
//! `[V4 Styles]` (custom `Format:` lines and defaults), and `[Events]` (`Dialogue:` lines;
//! `Comment:` and non-dialogue events are skipped), plus common inline override tags (`\an`, `\a`,
//! `\pos`, `\move`, `\fad`, `\b`, `\i`, `\u`, `\s`, `\fn`, `\fs`, `\fscx`, `\fscy`, `\fsp`,
//! `\frz`/`\fr`, `\c`/`\1c`–`\4c`, `\alpha`/`\1a`–`\4a`, `\bord`, `\shad`, `\blur`/`\be`,
//! `\k`/`\K`/`\kf`/`\ko`, `\q`, `\r`).
//!
//! `libass`-only features are intentionally out of scope and degrade safely:
//! - `\p<n>` vector drawing commands (`n > 0`) are suppressed until `\p0` so raw path commands do
//!   not leak into visible subtitle text;
//! - `\t(...)` animated transforms, 7-argument `\fade(...)`, `\clip`/`\iclip`, `\org`, 3D
//!   rotations (`\frx`/`\fry`), shearing (`\fax`/`\fay`), per-axis `\xbord`/`\ybord`/
//!   `\xshad`/`\yshad`, `\pbo`, `\fe`, `\kt`, and embedded `[Fonts]`/`[Graphics]` sections are
//!   ignored while preserving surrounding styled text.

use super::MAX_WEBVTT_BYTES;
use super::cue::{
    SubtitleAlign, SubtitleBorderStyle, SubtitleCue, SubtitleMargins, SubtitleStyle,
};
use super::webvtt::sanitize_time;
mod tags;
#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
mod tests;

use self::tags::{
    parse_ass_bool, parse_ass_style_color, parse_ass_timestamp, parse_dialogue_text,
    parse_finite_f32, parse_margin, parse_nonneg_f32, parse_pos_f32,
};

/// Maximum accepted ASS/SSA payload size in bytes (8 MiB, matching WebVTT).
pub(in crate::video) const MAX_ASS_BYTES: usize = MAX_WEBVTT_BYTES;
/// Maximum accepted number of valid non-empty `Dialogue` cues in a single ASS/SSA track.
pub(super) const MAX_ASS_CUES: usize = 65_536;
/// Maximum accepted number of `Style:` definitions in a single ASS/SSA track.
pub(super) const MAX_ASS_STYLES: usize = 4_096;
/// Maximum columns parsed from a `Format:` header.
const MAX_FORMAT_FIELDS: usize = 64;

const DEFAULT_PLAY_RES: (u32, u32) = (384, 288);

/// Reason an ASS/SSA payload could not be parsed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::video) enum AssError {
    InputTooLarge,
    MissingHeader,
    TooManyStyles,
    TooManyCues,
}

#[derive(Clone, Debug, PartialEq)]
struct AssEntry {
    cue: SubtitleCue,
    prefix_max_end: f64,
}

/// Sorted ASS/SSA cue interval table augmented with prefix maximum end times for fast overlap
/// queries and a deduplicated boundary table for scheduling the next cue transition.
#[derive(Clone, Debug, Default, PartialEq)]
pub(in crate::video) struct AssCueTable {
    entries: Vec<AssEntry>,
    boundaries: Vec<f64>,
}

impl AssCueTable {
    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub(super) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Returns indices of all cues active at `time` (`start <= time < end`), ordered by
    /// `(layer, start, order)` so higher layers paint on top.
    pub(in crate::video) fn active_indices_at(&self, time: f64) -> Vec<usize> {
        let t = sanitize_time(time);
        let upper = self.entries.partition_point(|e| e.cue.start <= t);
        let mut indices = Vec::new();
        let mut i = upper;
        while i > 0 {
            i -= 1;
            let entry = &self.entries[i];
            if entry.prefix_max_end <= t {
                break;
            }
            if entry.cue.end > t {
                indices.push(i);
            }
        }
        indices.sort_unstable_by(|&a, &b| {
            let ca = &self.entries[a].cue;
            let cb = &self.entries[b].cue;
            ca.layer
                .cmp(&cb.layer)
                .then_with(|| ca.start.total_cmp(&cb.start))
                .then_with(|| ca.order.cmp(&cb.order))
        });
        indices
    }

    /// Maps a slice of indices from [`Self::active_indices_at`] to their plain cue texts.
    pub(in crate::video) fn texts_for_indices(&self, indices: &[usize]) -> Vec<String> {
        indices.iter().map(|&idx| self.entries[idx].cue.text.clone()).collect()
    }

    /// Returns plain cue texts active at `time`, ordered by `(layer, start, order)`.
    pub(in crate::video) fn active_texts_at(&self, time: f64) -> Vec<String> {
        let indices = self.active_indices_at(time);
        self.texts_for_indices(&indices)
    }

    /// Returns structured styled cues active at `time`, ordered by `(layer, start, order)`.
    pub(in crate::video) fn active_styled_at(&self, time: f64) -> Vec<SubtitleCue> {
        self.active_indices_at(time)
            .into_iter()
            .map(|idx| self.entries[idx].cue.clone())
            .collect()
    }

    /// Returns the earliest cue boundary (`start` or `end`) strictly after `time`.
    pub(in crate::video) fn next_boundary_after(&self, time: f64) -> Option<f64> {
        let t = sanitize_time(time);
        let idx = self.boundaries.partition_point(|&b| b <= t);
        self.boundaries.get(idx).copied()
    }
}

/// Returns `true` when `input` begins (after an optional UTF-8 BOM, blank lines, and `;` comments)
/// with a recognized ASS/SSA section header.
pub(in crate::video) fn has_ass_header(input: &str) -> bool {
    let body = input.strip_prefix('\u{FEFF}').unwrap_or(input);
    for line in body.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with(';') {
            continue;
        }
        return matches!(
            parse_section(trimmed),
            Some(Section::ScriptInfo | Section::StylesV4Plus | Section::StylesV4 | Section::Events)
        );
    }
    false
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    ScriptInfo,
    StylesV4Plus,
    StylesV4,
    Events,
    Other,
}

fn parse_section(trimmed: &str) -> Option<Section> {
    let inner = trimmed.strip_prefix('[')?.strip_suffix(']')?.trim();
    if inner.eq_ignore_ascii_case("Script Info") {
        Some(Section::ScriptInfo)
    } else if inner.eq_ignore_ascii_case("V4+ Styles") {
        Some(Section::StylesV4Plus)
    } else if inner.eq_ignore_ascii_case("V4 Styles") {
        Some(Section::StylesV4)
    } else if inner.eq_ignore_ascii_case("Events") {
        Some(Section::Events)
    } else {
        Some(Section::Other)
    }
}

#[derive(Clone)]
pub(super) struct NamedStyle {
    pub(super) name: String,
    pub(super) style: SubtitleStyle,
    alignment: SubtitleAlign,
    margins: SubtitleMargins,
}

#[derive(Clone, Copy)]
enum StyleCol {
    Name,
    Fontname,
    Fontsize,
    PrimaryColour,
    SecondaryColour,
    OutlineColour,
    BackColour,
    Bold,
    Italic,
    Underline,
    StrikeOut,
    ScaleX,
    ScaleY,
    Spacing,
    Angle,
    BorderStyle,
    Outline,
    Shadow,
    Alignment,
    MarginL,
    MarginR,
    MarginV,
    Ignore,
}

#[derive(Clone, Copy)]
enum EventCol {
    Layer,
    Start,
    End,
    Style,
    Name,
    MarginL,
    MarginR,
    MarginV,
    Text,
    Ignore,
}

const DEFAULT_STYLE_V4PLUS: &[StyleCol] = &[
    StyleCol::Name, StyleCol::Fontname, StyleCol::Fontsize, StyleCol::PrimaryColour,
    StyleCol::SecondaryColour, StyleCol::OutlineColour, StyleCol::BackColour, StyleCol::Bold,
    StyleCol::Italic, StyleCol::Underline, StyleCol::StrikeOut, StyleCol::ScaleX,
    StyleCol::ScaleY, StyleCol::Spacing, StyleCol::Angle, StyleCol::BorderStyle,
    StyleCol::Outline, StyleCol::Shadow, StyleCol::Alignment, StyleCol::MarginL,
    StyleCol::MarginR, StyleCol::MarginV, StyleCol::Ignore,
];

const DEFAULT_STYLE_V4: &[StyleCol] = &[
    StyleCol::Name, StyleCol::Fontname, StyleCol::Fontsize, StyleCol::PrimaryColour,
    StyleCol::SecondaryColour, StyleCol::OutlineColour, StyleCol::BackColour, StyleCol::Bold,
    StyleCol::Italic, StyleCol::BorderStyle, StyleCol::Outline, StyleCol::Shadow,
    StyleCol::Alignment, StyleCol::MarginL, StyleCol::MarginR, StyleCol::MarginV,
    StyleCol::Ignore, StyleCol::Ignore,
];

const DEFAULT_EVENT_COLS: &[EventCol] = &[
    EventCol::Layer, EventCol::Start, EventCol::End, EventCol::Style, EventCol::Name,
    EventCol::MarginL, EventCol::MarginR, EventCol::MarginV, EventCol::Ignore, EventCol::Text,
];

fn parse_style_format(raw: &str) -> Vec<StyleCol> {
    raw.split(',')
        .take(MAX_FORMAT_FIELDS)
        .map(|col| match col.trim().to_ascii_lowercase().as_str() {
            "name" => StyleCol::Name,
            "fontname" => StyleCol::Fontname,
            "fontsize" => StyleCol::Fontsize,
            "primarycolour" | "primarycolor" => StyleCol::PrimaryColour,
            "secondarycolour" | "secondarycolor" => StyleCol::SecondaryColour,
            "outlinecolour" | "outlinecolor" | "tertiarycolour" | "tertiarycolor" => {
                StyleCol::OutlineColour
            }
            "backcolour" | "backcolor" => StyleCol::BackColour,
            "bold" => StyleCol::Bold,
            "italic" => StyleCol::Italic,
            "underline" => StyleCol::Underline,
            "strikeout" => StyleCol::StrikeOut,
            "scalex" => StyleCol::ScaleX,
            "scaley" => StyleCol::ScaleY,
            "spacing" => StyleCol::Spacing,
            "angle" => StyleCol::Angle,
            "borderstyle" => StyleCol::BorderStyle,
            "outline" => StyleCol::Outline,
            "shadow" => StyleCol::Shadow,
            "alignment" => StyleCol::Alignment,
            "marginl" => StyleCol::MarginL,
            "marginr" => StyleCol::MarginR,
            "marginv" => StyleCol::MarginV,
            _ => StyleCol::Ignore,
        })
        .collect()
}

fn parse_event_format(raw: &str) -> Vec<EventCol> {
    raw.split(',')
        .take(MAX_FORMAT_FIELDS)
        .map(|col| match col.trim().to_ascii_lowercase().as_str() {
            "layer" => EventCol::Layer,
            "start" => EventCol::Start,
            "end" => EventCol::End,
            "style" => EventCol::Style,
            "name" | "actor" => EventCol::Name,
            "marginl" => EventCol::MarginL,
            "marginr" => EventCol::MarginR,
            "marginv" => EventCol::MarginV,
            "text" => EventCol::Text,
            _ => EventCol::Ignore,
        })
        .collect()
}

/// Parses `input` as ASS (v4+) or SSA (v4) using the default byte, style, and cue limits.
pub(in crate::video) fn parse_ass(input: &str) -> Result<AssCueTable, AssError> {
    parse_ass_with_limits(input, MAX_ASS_BYTES, MAX_ASS_STYLES, MAX_ASS_CUES)
}

/// Parses `input` as ASS (v4+) or SSA (v4) with explicit byte, style, and cue caps.
pub(super) fn parse_ass_with_limits(
    input: &str,
    max_bytes: usize,
    max_styles: usize,
    max_cues: usize,
) -> Result<AssCueTable, AssError> {
    if input.len() > max_bytes {
        return Err(AssError::InputTooLarge);
    }
    if !has_ass_header(input) {
        return Err(AssError::MissingHeader);
    }

    let body = input.strip_prefix('\u{FEFF}').unwrap_or(input);
    let mut section = Section::Other;
    let mut play_res_x: Option<u32> = None;
    let mut play_res_y: Option<u32> = None;
    let mut wrap_style: u8 = 0;
    let mut style_fmt: Option<Vec<StyleCol>> = None;
    let mut event_fmt: Option<Vec<EventCol>> = None;
    let mut styles: Vec<NamedStyle> = Vec::new();
    let mut entries: Vec<AssEntry> = Vec::new();

    for raw_line in body.lines() {
        let line = raw_line.trim_end_matches('\r');
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with(';') {
            continue;
        }
        if let Some(next) = parse_section(trimmed) {
            section = next;
            if matches!(section, Section::StylesV4Plus | Section::StylesV4) {
                style_fmt = None;
            } else if section == Section::Events {
                event_fmt = None;
            }
            continue;
        }
        match section {
            Section::ScriptInfo => {
                if let Some((k, v)) = trimmed.split_once(':') {
                    let key = k.trim();
                    let val = v.trim();
                    if key.eq_ignore_ascii_case("PlayResX") {
                        play_res_x = val.parse::<u32>().ok().filter(|&n| n > 0);
                    } else if key.eq_ignore_ascii_case("PlayResY") {
                        play_res_y = val.parse::<u32>().ok().filter(|&n| n > 0);
                    } else if key.eq_ignore_ascii_case("WrapStyle")
                        && let Ok(w @ 0..=3) = val.parse::<u8>()
                    {
                        wrap_style = w;
                    }
                }
            }
            Section::StylesV4Plus | Section::StylesV4 => {
                let Some((k, v)) = trimmed.split_once(':') else { continue };
                let key = k.trim();
                if key.eq_ignore_ascii_case("Format") {
                    let cols = parse_style_format(v);
                    if !cols.is_empty() {
                        style_fmt = Some(cols);
                    }
                } else if key.eq_ignore_ascii_case("Style") {
                    if styles.len() >= max_styles {
                        return Err(AssError::TooManyStyles);
                    }
                    let is_v4 = section == Section::StylesV4;
                    let cols = style_fmt
                        .as_deref()
                        .unwrap_or(if is_v4 { DEFAULT_STYLE_V4 } else { DEFAULT_STYLE_V4PLUS });
                    if let Some(parsed) = parse_style_line(v, cols, is_v4) {
                        styles.push(parsed);
                    }
                }
            }
            Section::Events => {
                let Some((k, v)) = line.split_once(':') else { continue };
                let key = k.trim();
                if key.eq_ignore_ascii_case("Format") {
                    let cols = parse_event_format(v);
                    if !cols.is_empty() {
                        event_fmt = Some(cols);
                    }
                } else if key.eq_ignore_ascii_case("Dialogue") {
                    let cols = event_fmt.as_deref().unwrap_or(DEFAULT_EVENT_COLS);
                    let play_res = resolve_play_res(play_res_x, play_res_y);
                    let Ok(order) = u32::try_from(entries.len()) else {
                        return Err(AssError::TooManyCues);
                    };
                    if let Some(cue) =
                        parse_dialogue_line(v, cols, &styles, play_res, wrap_style, order)
                    {
                        if entries.len() >= max_cues {
                            return Err(AssError::TooManyCues);
                        }
                        let end = cue.end;
                        entries.push(AssEntry { cue, prefix_max_end: end });
                    }
                }
            }
            Section::Other => {}
        }
    }

    entries.sort_unstable_by(|a, b| {
        a.cue.start.total_cmp(&b.cue.start).then_with(|| a.cue.order.cmp(&b.cue.order))
    });
    let mut max_end = 0.0_f64;
    let mut boundaries = Vec::with_capacity(entries.len().saturating_mul(2));
    for entry in &mut entries {
        if entry.cue.end > max_end {
            max_end = entry.cue.end;
        }
        entry.prefix_max_end = max_end;
        boundaries.push(entry.cue.start);
        boundaries.push(entry.cue.end);
    }
    boundaries.sort_unstable_by(f64::total_cmp);
    boundaries.dedup();
    Ok(AssCueTable { entries, boundaries })
}

fn resolve_play_res(x: Option<u32>, y: Option<u32>) -> (u32, u32) {
    match (x, y) {
        (Some(x), Some(y)) => (x, y),
        (Some(1280), None) => (1280, 1024),
        (Some(x), None) => (x, (x.saturating_mul(3) / 4).max(1)),
        (None, Some(1024)) => (1280, 1024),
        (None, Some(y)) => ((y.saturating_mul(4) / 3).max(1), y),
        (None, None) => DEFAULT_PLAY_RES,
    }
}

fn normalize_style_name(name: &str) -> &str {
    let trimmed = name.trim();
    trimmed.strip_prefix('*').unwrap_or(trimmed).trim()
}

pub(super) fn find_style<'a>(styles: &'a [NamedStyle], name: &str) -> Option<&'a NamedStyle> {
    let needle = normalize_style_name(name);
    styles.iter().rev().find(|s| s.name.eq_ignore_ascii_case(needle))
}

fn parse_style_line(raw: &str, cols: &[StyleCol], is_v4: bool) -> Option<NamedStyle> {
    let mut name = String::new();
    let mut style = SubtitleStyle::ass_default();
    let mut alignment = SubtitleAlign::BottomCenter;
    let mut margins = SubtitleMargins::default();

    for (&col, field) in cols.iter().zip(raw.split(',')) {
        let val = field.trim();
        match col {
            StyleCol::Name => name = normalize_style_name(val).to_owned(),
            StyleCol::Fontname if !val.is_empty() => style.font_name = val.to_owned(),
            StyleCol::Fontsize => {
                if let Some(sz) = parse_pos_f32(val) {
                    style.font_size = Some(sz);
                }
            }
            StyleCol::PrimaryColour => {
                if let Some(c) = parse_ass_style_color(val) {
                    style.primary_color = c;
                }
            }
            StyleCol::SecondaryColour => {
                if let Some(c) = parse_ass_style_color(val) {
                    style.secondary_color = c;
                }
            }
            StyleCol::OutlineColour => {
                if let Some(c) = parse_ass_style_color(val) {
                    style.outline_color = c;
                }
            }
            StyleCol::BackColour => {
                if let Some(c) = parse_ass_style_color(val) {
                    style.back_color = c;
                }
            }
            StyleCol::Bold => style.bold = parse_ass_bool(val).unwrap_or(style.bold),
            StyleCol::Italic => style.italic = parse_ass_bool(val).unwrap_or(style.italic),
            StyleCol::Underline => {
                style.underline = parse_ass_bool(val).unwrap_or(style.underline);
            }
            StyleCol::StrikeOut => {
                style.strikeout = parse_ass_bool(val).unwrap_or(style.strikeout);
            }
            StyleCol::ScaleX => style.scale_x = parse_nonneg_f32(val).unwrap_or(style.scale_x),
            StyleCol::ScaleY => style.scale_y = parse_nonneg_f32(val).unwrap_or(style.scale_y),
            StyleCol::Spacing => style.spacing = parse_finite_f32(val).unwrap_or(style.spacing),
            StyleCol::Angle => style.angle = parse_finite_f32(val).unwrap_or(style.angle),
            StyleCol::BorderStyle => {
                style.border_style = if val.parse::<i32>().ok() == Some(3) {
                    SubtitleBorderStyle::OpaqueBox
                } else {
                    SubtitleBorderStyle::OutlineAndShadow
                };
            }
            StyleCol::Outline => style.outline = parse_nonneg_f32(val).unwrap_or(style.outline),
            StyleCol::Shadow => style.shadow = parse_nonneg_f32(val).unwrap_or(style.shadow),
            StyleCol::Alignment => {
                if let Ok(code) = val.parse::<u8>() {
                    let parsed = if is_v4 {
                        SubtitleAlign::from_ssa(code)
                    } else {
                        SubtitleAlign::from_numpad(code)
                    };
                    if let Some(a) = parsed {
                        alignment = a;
                    }
                }
            }
            StyleCol::MarginL => margins.left = parse_margin(val).unwrap_or(margins.left),
            StyleCol::MarginR => margins.right = parse_margin(val).unwrap_or(margins.right),
            StyleCol::MarginV => margins.vertical = parse_margin(val).unwrap_or(margins.vertical),
            StyleCol::Fontname | StyleCol::Ignore => {}
        }
    }
    (!name.is_empty()).then_some(NamedStyle { name, style, alignment, margins })
}

fn parse_dialogue_line(
    raw: &str,
    cols: &[EventCol],
    styles: &[NamedStyle],
    play_res: (u32, u32),
    wrap_style: u8,
    order: u32,
) -> Option<SubtitleCue> {
    let mut layer = 0_i32;
    let mut start = None;
    let mut end = None;
    let mut style_name = "";
    let mut actor = "";
    let mut ml = 0_i32;
    let mut mr = 0_i32;
    let mut mv = 0_i32;
    let mut text_raw = None;

    for (&col, field) in cols.iter().zip(raw.splitn(cols.len(), ',')) {
        match col {
            EventCol::Layer => layer = field.trim().parse::<i32>().unwrap_or(0),
            EventCol::Start => start = parse_ass_timestamp(field),
            EventCol::End => end = parse_ass_timestamp(field),
            EventCol::Style => style_name = normalize_style_name(field),
            EventCol::Name => actor = field.trim(),
            EventCol::MarginL => ml = parse_margin(field.trim()).unwrap_or(0),
            EventCol::MarginR => mr = parse_margin(field.trim()).unwrap_or(0),
            EventCol::MarginV => mv = parse_margin(field.trim()).unwrap_or(0),
            EventCol::Text => text_raw = Some(field),
            EventCol::Ignore => {}
        }
    }

    let (start, end, text_raw) = (start?, end?, text_raw?);
    if !start.is_finite() || !end.is_finite() || end <= start {
        return None;
    }

    let resolved = find_style(styles, style_name).or_else(|| find_style(styles, "Default"));
    let base_style = resolved.map_or_else(SubtitleStyle::ass_default, |s| s.style.clone());
    let base_align = resolved.map_or(SubtitleAlign::BottomCenter, |s| s.alignment);
    let base_margins = resolved.map_or_else(SubtitleMargins::default, |s| s.margins);
    let margins = SubtitleMargins {
        left: if ml > 0 { ml } else { base_margins.left },
        right: if mr > 0 { mr } else { base_margins.right },
        vertical: if mv > 0 { mv } else { base_margins.vertical },
    };

    let parsed = parse_dialogue_text(text_raw, &base_style, base_align, styles, wrap_style);
    if parsed.text.is_empty() {
        return None;
    }

    Some(SubtitleCue {
        start,
        end,
        layer,
        order,
        play_res: Some(play_res),
        style_name: style_name.to_owned(),
        actor: actor.to_owned(),
        margins,
        alignment: parsed.alignment,
        position: parsed.position,
        fade: parsed.fade,
        style: base_style,
        text: parsed.text,
        runs: parsed.runs,
    })
}
