//! ASS/SSA inline override-tag, escape, color, and timestamp parsing helpers.

use super::super::cue::{
    SubtitleAlign, SubtitleFade, SubtitlePosition, SubtitleRun, SubtitleStyle,
};
use super::{NamedStyle, find_style};
use rune_core::Color;

/// Maximum styled runs kept for a single `Dialogue` line (excess text coalesces into the tail).
const MAX_RUNS_PER_CUE: usize = 1_024;

pub(super) struct ParsedText {
    pub(super) alignment: SubtitleAlign,
    pub(super) position: Option<SubtitlePosition>,
    pub(super) fade: Option<SubtitleFade>,
    pub(super) text: String,
    pub(super) runs: Vec<SubtitleRun>,
}

struct TagState<'a> {
    base: &'a SubtitleStyle,
    styles: &'a [NamedStyle],
    cur: SubtitleStyle,
    alignment: SubtitleAlign,
    align_set: bool,
    position: Option<SubtitlePosition>,
    fade: Option<SubtitleFade>,
    wrap_style: u8,
    drawing: bool,
    pending_karaoke_ms: Option<u32>,
}

pub(super) fn parse_dialogue_text(
    raw: &str,
    base: &SubtitleStyle,
    base_align: SubtitleAlign,
    styles: &[NamedStyle],
    wrap_style: u8,
) -> ParsedText {
    let mut state = TagState {
        base,
        styles,
        cur: base.clone(),
        alignment: base_align,
        align_set: false,
        position: None,
        fade: None,
        wrap_style,
        drawing: false,
        pending_karaoke_ms: None,
    };
    let mut plain = String::new();
    let mut runs: Vec<SubtitleRun> = Vec::new();
    let mut rest = raw;

    while !rest.is_empty() {
        if let Some(open) = rest.find('{')
            && let Some(close_rel) = rest[open + 1..].find('}')
        {
            if open > 0 {
                push_text_segment(&rest[..open], &mut state, &mut plain, &mut runs);
            }
            let block = &rest[open + 1..open + 1 + close_rel];
            for_each_override_tag(block, |tag| state.apply_tag(tag));
            rest = &rest[open + 1 + close_rel + 1..];
        } else {
            push_text_segment(rest, &mut state, &mut plain, &mut runs);
            break;
        }
    }

    ParsedText {
        alignment: state.alignment,
        position: state.position,
        fade: state.fade,
        text: plain,
        runs,
    }
}

fn push_text_segment(
    segment: &str,
    state: &mut TagState<'_>,
    plain: &mut String,
    runs: &mut Vec<SubtitleRun>,
) {
    if state.drawing || segment.is_empty() {
        return;
    }
    let mut decoded = String::with_capacity(segment.len());
    let mut chars = segment.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.peek().copied() {
                Some('N') => {
                    chars.next();
                    decoded.push('\n');
                }
                Some('n') => {
                    chars.next();
                    decoded.push(if state.wrap_style == 2 { '\n' } else { ' ' });
                }
                Some('h') => {
                    chars.next();
                    decoded.push('\u{00A0}');
                }
                _ => decoded.push('\\'),
            }
        } else {
            decoded.push(ch);
        }
    }
    if decoded.is_empty() {
        return;
    }
    plain.push_str(&decoded);
    let karaoke_ms = state.pending_karaoke_ms.take();
    if karaoke_ms.is_none()
        && let Some(last) = runs.last_mut()
        && last.style == state.cur
    {
        last.text.push_str(&decoded);
    } else if runs.len() >= MAX_RUNS_PER_CUE
        && let Some(last) = runs.last_mut()
    {
        last.text.push_str(&decoded);
    } else {
        runs.push(SubtitleRun { text: decoded, style: state.cur.clone(), karaoke_ms });
    }
}

fn for_each_override_tag(block: &str, mut f: impl FnMut(&str)) {
    let bytes = block.as_bytes();
    let mut depth = 0_usize;
    let mut start: Option<usize> = None;
    for (i, &b) in bytes.iter().enumerate() {
        match b {
            b'(' => depth = depth.saturating_add(1),
            b')' => depth = depth.saturating_sub(1),
            b'\\' if depth == 0 => {
                if let Some(s) = start {
                    f(&block[s..i]);
                }
                start = Some(i + 1);
            }
            _ => {}
        }
    }
    if let Some(s) = start {
        f(&block[s..]);
    }
}

fn starts_digit_or_empty(s: &str) -> bool {
    s.as_bytes().first().is_none_or(u8::is_ascii_digit)
}

fn starts_num_or_empty(s: &str) -> bool {
    s.as_bytes().first().is_none_or(|b| b.is_ascii_digit() || matches!(b, b'.' | b'-' | b'+'))
}

fn starts_color_or_empty(s: &str) -> bool {
    s.as_bytes().first().is_none_or(|b| b.is_ascii_digit() || matches!(b, b'&' | b'H' | b'h'))
}

impl TagState<'_> {
    fn apply_tag(&mut self, raw: &str) {
        let tag = raw.trim();
        if tag.is_empty() {
            return;
        }
        if let Some(arg) = tag.strip_prefix("alpha") {
            self.apply_all_alpha(arg);
        } else if let Some(arg) = tag.strip_prefix("an") {
            if !self.align_set
                && let Ok(code) = arg.trim().parse::<u8>()
                && let Some(a) = SubtitleAlign::from_numpad(code)
            {
                self.alignment = a;
                self.align_set = true;
            }
        } else if let Some(arg) = tag.strip_prefix('a').filter(|r| starts_digit_or_empty(r)) {
            if !self.align_set
                && let Ok(code) = arg.trim().parse::<u8>()
                && let Some(a) = SubtitleAlign::from_ssa(code)
            {
                self.alignment = a;
                self.align_set = true;
            }
        } else if let Some(arg) = tag.strip_prefix("bord") {
            self.cur.outline = parse_nonneg_or(arg, self.base.outline);
        } else if let Some(arg) = tag.strip_prefix("blur").or_else(|| tag.strip_prefix("be")) {
            self.cur.blur = parse_nonneg_or(arg, self.base.blur);
        } else if let Some(arg) = tag.strip_prefix('b').filter(|r| starts_digit_or_empty(r)) {
            let arg = arg.trim();
            if arg.is_empty() {
                self.cur.bold = self.base.bold;
                self.cur.font_weight = self.base.font_weight;
            } else if let Ok(v) = arg.parse::<u16>() {
                match v {
                    0 => (self.cur.bold, self.cur.font_weight) = (false, None),
                    1 => (self.cur.bold, self.cur.font_weight) = (true, None),
                    w => (self.cur.bold, self.cur.font_weight) = (w >= 600, Some(w)),
                }
            }
        } else if tag.starts_with("clip") || tag.starts_with("iclip") || tag.starts_with("fade") {
            // Unsupported libass tags; ignore cleanly.
        } else if let Some(arg) = tag.strip_prefix("1c") {
            self.cur.primary_color = apply_rgb(self.cur.primary_color, self.base.primary_color, arg);
        } else if let Some(arg) = tag.strip_prefix("2c") {
            self.cur.secondary_color =
                apply_rgb(self.cur.secondary_color, self.base.secondary_color, arg);
        } else if let Some(arg) = tag.strip_prefix("3c") {
            self.cur.outline_color = apply_rgb(self.cur.outline_color, self.base.outline_color, arg);
        } else if let Some(arg) = tag.strip_prefix("4c") {
            self.cur.back_color = apply_rgb(self.cur.back_color, self.base.back_color, arg);
        } else if let Some(arg) = tag.strip_prefix('c').filter(|r| starts_color_or_empty(r)) {
            self.cur.primary_color = apply_rgb(self.cur.primary_color, self.base.primary_color, arg);
        } else if let Some(arg) = tag.strip_prefix("1a") {
            self.cur.primary_color =
                apply_alpha(self.cur.primary_color, self.base.primary_color, arg);
        } else if let Some(arg) = tag.strip_prefix("2a") {
            self.cur.secondary_color =
                apply_alpha(self.cur.secondary_color, self.base.secondary_color, arg);
        } else if let Some(arg) = tag.strip_prefix("3a") {
            self.cur.outline_color =
                apply_alpha(self.cur.outline_color, self.base.outline_color, arg);
        } else if let Some(arg) = tag.strip_prefix("4a") {
            self.cur.back_color = apply_alpha(self.cur.back_color, self.base.back_color, arg);
        } else if let Some(arg) = tag.strip_prefix("fad(") {
            if self.fade.is_none()
                && let Some([t1, t2]) = parse_paren_u32::<2>(arg)
            {
                self.fade = Some(SubtitleFade { in_ms: t1, out_ms: t2 });
            }
        } else if let Some(arg) = tag.strip_prefix("fn") {
            let name = arg.trim();
            self.cur.font_name =
                if name.is_empty() { self.base.font_name.clone() } else { name.to_owned() };
        } else if let Some(arg) = tag.strip_prefix("fscx") {
            self.cur.scale_x = parse_nonneg_or(arg, self.base.scale_x);
        } else if let Some(arg) = tag.strip_prefix("fscy") {
            self.cur.scale_y = parse_nonneg_or(arg, self.base.scale_y);
        } else if let Some(arg) = tag.strip_prefix("fsp") {
            self.cur.spacing = parse_finite_or(arg, self.base.spacing);
        } else if let Some(arg) = tag.strip_prefix("fs").filter(|r| starts_num_or_empty(r)) {
            let arg = arg.trim();
            self.cur.font_size =
                if arg.is_empty() { self.base.font_size } else { parse_pos_f32(arg).or(self.cur.font_size) };
        } else if let Some(arg) = tag.strip_prefix("frz") {
            self.cur.angle = parse_finite_or(arg, self.base.angle);
        } else if let Some(arg) = tag.strip_prefix("fr").filter(|r| starts_num_or_empty(r)) {
            self.cur.angle = parse_finite_or(arg, self.base.angle);
        } else if let Some(arg) = tag.strip_prefix('i').filter(|r| starts_digit_or_empty(r)) {
            self.cur.italic = parse_flag_or(arg, self.base.italic);
        } else if let Some(arg) = tag
            .strip_prefix("kf")
            .or_else(|| tag.strip_prefix("ko"))
            .or_else(|| tag.strip_prefix('k').filter(|r| starts_digit_or_empty(r)))
            .or_else(|| tag.strip_prefix('K').filter(|r| starts_digit_or_empty(r)))
        {
            if let Ok(cs) = arg.trim().parse::<u32>() {
                self.pending_karaoke_ms = Some(cs.saturating_mul(10));
            }
        } else if let Some(arg) = tag.strip_prefix("move(") {
            if self.position.is_none() {
                self.position = parse_move_args(arg);
            }
        } else if let Some(arg) = tag.strip_prefix("pos(") {
            if self.position.is_none()
                && let Some([x, y]) = parse_paren_f32::<2>(arg)
            {
                self.position = Some(SubtitlePosition::Static { x, y });
            }
        } else if let Some(arg) = tag.strip_prefix('p').filter(|r| starts_digit_or_empty(r)) {
            self.drawing = arg.trim().parse::<u32>().is_ok_and(|n| n > 0);
        } else if let Some(arg) = tag.strip_prefix('q').filter(|r| starts_digit_or_empty(r)) {
            if let Ok(w @ 0..=3) = arg.trim().parse::<u8>() {
                self.wrap_style = w;
            }
        } else if let Some(arg) = tag.strip_prefix('r') {
            let name = arg.trim();
            self.cur = if name.is_empty() {
                self.base.clone()
            } else {
                find_style(self.styles, name).map_or_else(|| self.base.clone(), |s| s.style.clone())
            };
        } else if let Some(arg) = tag.strip_prefix("shad") {
            self.cur.shadow = parse_nonneg_or(arg, self.base.shadow);
        } else if let Some(arg) = tag.strip_prefix('s').filter(|r| starts_digit_or_empty(r)) {
            self.cur.strikeout = parse_flag_or(arg, self.base.strikeout);
        } else if let Some(arg) = tag.strip_prefix('u').filter(|r| starts_digit_or_empty(r)) {
            self.cur.underline = parse_flag_or(arg, self.base.underline);
        }
    }

    fn apply_all_alpha(&mut self, arg: &str) {
        self.cur.primary_color = apply_alpha(self.cur.primary_color, self.base.primary_color, arg);
        self.cur.secondary_color =
            apply_alpha(self.cur.secondary_color, self.base.secondary_color, arg);
        self.cur.outline_color = apply_alpha(self.cur.outline_color, self.base.outline_color, arg);
        self.cur.back_color = apply_alpha(self.cur.back_color, self.base.back_color, arg);
    }
}

fn apply_rgb(cur: Color, base: Color, arg: &str) -> Color {
    let trimmed = arg.trim();
    if trimmed.is_empty() {
        return Color { a: cur.a, ..base };
    }
    match parse_ass_rgb_override(trimmed) {
        Some((r, g, b)) => Color { a: cur.a, ..Color::srgb_u8(r, g, b) },
        None => cur,
    }
}

fn apply_alpha(cur: Color, base: Color, arg: &str) -> Color {
    let trimmed = arg.trim();
    if trimmed.is_empty() {
        return cur.alpha(base.a);
    }
    match parse_ass_alpha_override(trimmed) {
        Some(a) => cur.alpha(a),
        None => cur,
    }
}

pub(super) fn parse_ass_style_color(raw: &str) -> Option<Color> {
    let s = raw.trim().trim_end_matches('&');
    let val = if let Some(hex) = s.strip_prefix("&H").or_else(|| s.strip_prefix("&h")) {
        if hex.is_empty() || hex.len() > 8 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        u32::from_str_radix(hex, 16).ok()?
    } else {
        let n = s.parse::<i64>().ok()?;
        if !(i64::from(i32::MIN)..=i64::from(u32::MAX)).contains(&n) {
            return None;
        }
        n as u32
    };
    let r = (val & 0xFF) as u8;
    let g = ((val >> 8) & 0xFF) as u8;
    let b = ((val >> 16) & 0xFF) as u8;
    let aa = ((val >> 24) & 0xFF) as u8;
    Some(Color::srgba_u8(r, g, b, 255 - aa))
}

fn parse_ass_hex_or_dec(raw: &str) -> Option<u32> {
    let s = raw.trim().trim_end_matches('&');
    let hex = s
        .strip_prefix("&H")
        .or_else(|| s.strip_prefix("&h"))
        .or_else(|| s.strip_prefix('H'))
        .or_else(|| s.strip_prefix('h'));
    if let Some(hex) = hex {
        if hex.is_empty() || hex.len() > 8 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        u32::from_str_radix(hex, 16).ok()
    } else {
        s.parse::<u32>().ok()
    }
}

fn parse_ass_rgb_override(raw: &str) -> Option<(u8, u8, u8)> {
    let val = parse_ass_hex_or_dec(raw)?;
    Some(((val & 0xFF) as u8, ((val >> 8) & 0xFF) as u8, ((val >> 16) & 0xFF) as u8))
}

fn parse_ass_alpha_override(raw: &str) -> Option<f32> {
    let val = parse_ass_hex_or_dec(raw)?;
    Some(f32::from(255 - (val & 0xFF) as u8) / 255.0)
}

pub(super) fn parse_ass_timestamp(raw: &str) -> Option<f64> {
    let (h_str, rest) = raw.trim().split_once(':')?;
    let (m_str, s_str) = rest.split_once(':')?;
    if h_str.is_empty() || !h_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if m_str.is_empty() || !m_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let h = h_str.parse::<u64>().ok().filter(|&v| v <= 999_999)?;
    let m = m_str.parse::<u64>().ok().filter(|&v| v < 60)?;
    let (whole_str, frac) = match s_str.split_once('.') {
        Some((w, f)) => {
            if f.is_empty() || f.len() > 6 || !f.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let num = f.parse::<u64>().ok()?;
            let denom = 10_u64.pow(f.len() as u32);
            (w, num as f64 / denom as f64)
        }
        None => (s_str, 0.0),
    };
    if whole_str.is_empty() || !whole_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let sec = whole_str.parse::<u64>().ok().filter(|&v| v < 60)?;
    let total = (h * 3600 + m * 60 + sec) as f64 + frac;
    total.is_finite().then_some(total)
}

fn parse_paren_inner(after_open: &str) -> Option<&str> {
    let (inner, _) = after_open.split_once(')')?;
    Some(inner)
}

fn parse_paren_f32<const N: usize>(after_open: &str) -> Option<[f32; N]> {
    let mut parts = parse_paren_inner(after_open)?.split(',');
    let mut out = [0.0_f32; N];
    for slot in &mut out {
        *slot = parse_finite_f32(parts.next()?.trim())?;
    }
    parts.next().is_none().then_some(out)
}

fn parse_paren_u32<const N: usize>(after_open: &str) -> Option<[u32; N]> {
    let mut parts = parse_paren_inner(after_open)?.split(',');
    let mut out = [0_u32; N];
    for slot in &mut out {
        *slot = parts.next()?.trim().parse::<u32>().ok()?;
    }
    parts.next().is_none().then_some(out)
}

fn parse_move_args(after_open: &str) -> Option<SubtitlePosition> {
    let mut parts = parse_paren_inner(after_open)?.split(',').map(str::trim);
    let x1 = parse_finite_f32(parts.next()?)?;
    let y1 = parse_finite_f32(parts.next()?)?;
    let x2 = parse_finite_f32(parts.next()?)?;
    let y2 = parse_finite_f32(parts.next()?)?;
    match (parts.next(), parts.next(), parts.next()) {
        (None, None, None) => {
            Some(SubtitlePosition::Move { x1, y1, x2, y2, start_ms: None, end_ms: None })
        }
        (Some(t1), Some(t2), None) => Some(SubtitlePosition::Move {
            x1,
            y1,
            x2,
            y2,
            start_ms: Some(parse_finite_f32(t1)?),
            end_ms: Some(parse_finite_f32(t2)?),
        }),
        _ => None,
    }
}

pub(super) fn parse_ass_bool(s: &str) -> Option<bool> {
    s.parse::<i32>().ok().map(|v| v != 0)
}

pub(super) fn parse_margin(s: &str) -> Option<i32> {
    s.parse::<i32>().ok().map(|v| v.max(0))
}

pub(super) fn parse_finite_f32(s: &str) -> Option<f32> {
    s.parse::<f32>().ok().filter(|v| v.is_finite())
}

pub(super) fn parse_nonneg_f32(s: &str) -> Option<f32> {
    parse_finite_f32(s).filter(|&v| v >= 0.0)
}

pub(super) fn parse_pos_f32(s: &str) -> Option<f32> {
    parse_finite_f32(s).filter(|&v| v > 0.0)
}

fn parse_nonneg_or(arg: &str, fallback: f32) -> f32 {
    let t = arg.trim();
    if t.is_empty() { fallback } else { parse_nonneg_f32(t).unwrap_or(fallback) }
}

fn parse_finite_or(arg: &str, fallback: f32) -> f32 {
    let t = arg.trim();
    if t.is_empty() { fallback } else { parse_finite_f32(t).unwrap_or(fallback) }
}

fn parse_flag_or(arg: &str, fallback: bool) -> bool {
    let t = arg.trim();
    if t.is_empty() { fallback } else { parse_ass_bool(t).unwrap_or(fallback) }
}
