//! Shortcut-only inline code spans (`` `⌘⇧K` ``, `` `⌥⌘K` ``, `` `⌘⏎` ``, `` `Esc` ``,
//! `` `Ctrl+Shift+P` ``) rendered as Compact Square inline keycaps while preserving the original
//! authored shortcut text for selection, copy, search, and accessibility.

use std::borrow::Cow;

use rune::{InlineAlign, InlineBox, Shadow};

use super::*;

const HORIZONTAL_PULL: f32 = 0.3;
/// Zero-advance non-breaking placeholder replacing concealed shortcut bytes so `CaseSource` keeps
/// a non-empty atomic span for Find highlight reads and partial drag selections across the box.
const PLACEHOLDER: &str = "\u{2060}";

pub(in crate::markdown) struct ShortcutHit {
    pub(in crate::markdown) code_range: Range<usize>,
    pub(in crate::markdown) lead_pad: Option<Range<usize>>,
    pub(in crate::markdown) trail_pad: Option<Range<usize>>,
    /// Keycap labels grouped by chord stroke (`⌘K ⌘S` -> `[["⌘", "K"], ["⌘", "S"]]`).
    pub(in crate::markdown) strokes: Vec<Vec<String>>,
}

impl ShortcutHit {
    pub(in crate::markdown) fn full_range(&self) -> Range<usize> {
        let start = self.lead_pad.as_ref().map_or(self.code_range.start, |r| r.start);
        let end = self.trail_pad.as_ref().map_or(self.code_range.end, |r| r.end);
        start..end
    }

    pub(in crate::markdown) fn matches_pad(&self, range: Range<usize>) -> bool {
        self.lead_pad.as_ref() == Some(&range) || self.trail_pad.as_ref() == Some(&range)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum ModKind {
    Ctrl = 0,
    Alt = 1,
    Shift = 2,
    Cmd = 3,
    Super = 4,
    Meta = 5,
    Win = 6,
    Hyper = 7,
}

fn push_mod(seen: &mut u8, kind: ModKind) -> bool {
    let bit = 1u8 << (kind as u8);
    if *seen & bit != 0 {
        return false;
    }
    *seen |= bit;
    true
}

fn mod_glyph_kind(ch: char) -> Option<ModKind> {
    match ch {
        '⌃' => Some(ModKind::Ctrl),
        '⌥' => Some(ModKind::Alt),
        '⇧' => Some(ModKind::Shift),
        '⌘' => Some(ModKind::Cmd),
        _ => None,
    }
}

fn is_mod_glyph(ch: char) -> bool {
    mod_glyph_kind(ch).is_some()
}

fn is_arrow_glyph(ch: char) -> bool {
    matches!(ch, '←' | '→' | '↑' | '↓' | '↖' | '↘')
}

fn is_key_symbol(ch: char) -> bool {
    rune::text::is_keyboard_symbol(ch) || is_arrow_glyph(ch) || ch == '␣'
}

fn is_chord_punct_key(ch: char) -> bool {
    matches!(
        ch,
        '/' | ',' | '.' | '[' | ']' | '-' | '=' | '`' | '\\' | '\'' | ';' | '+' | '?' | '~' | ':' | '<' | '>'
    )
}

const F_KEYS: [&str; 24] = [
    "F1", "F2", "F3", "F4", "F5", "F6", "F7", "F8", "F9", "F10", "F11", "F12",
    "F13", "F14", "F15", "F16", "F17", "F18", "F19", "F20", "F21", "F22", "F23", "F24",
];

/// Parses `"F1"`..`"F24"` (or `"f1"`..`"f24"` when `allow_lower` is true inside a modifier chord).
fn parse_f_key(s: &str, allow_lower: bool) -> Option<&'static str> {
    let digits = s
        .strip_prefix('F')
        .or_else(|| allow_lower.then(|| s.strip_prefix('f')).flatten())?;
    if digits.is_empty() || digits.starts_with(['0', '+']) {
        return None;
    }
    let n: u8 = digits.parse().ok()?;
    (1..=24).contains(&n).then(|| F_KEYS[usize::from(n - 1)])
}

/// Canonical `(ModKind, label)` for a modifier glyph or properly cased modifier word.
/// Requires exact TitleCase (`Ctrl`, `Cmd`, ...) or ALL-CAPS (`CTRL`, `CMD`, ...) so lowercase
/// code expressions and identifiers (`mod+1`, `shift++`, `alt-0`, `command-menu`) stay plain code.
fn parse_mod_word(s: &str) -> Option<(ModKind, &'static str)> {
    match s {
        "⌃" => Some((ModKind::Ctrl, "⌃")),
        "⌥" => Some((ModKind::Alt, "⌥")),
        "⇧" => Some((ModKind::Shift, "⇧")),
        "⌘" => Some((ModKind::Cmd, "⌘")),
        "Ctrl" | "CTRL" => Some((ModKind::Ctrl, "CTRL")),
        "Control" | "CONTROL" => Some((ModKind::Ctrl, "CONTROL")),
        "Cmd" | "CMD" => Some((ModKind::Cmd, "CMD")),
        "Command" | "COMMAND" => Some((ModKind::Cmd, "COMMAND")),
        "Alt" | "ALT" => Some((ModKind::Alt, "ALT")),
        "Opt" | "OPT" => Some((ModKind::Alt, "OPT")),
        "Option" | "OPTION" => Some((ModKind::Alt, "OPTION")),
        "Shift" | "SHIFT" => Some((ModKind::Shift, "SHIFT")),
        "Super" | "SUPER" => Some((ModKind::Super, "SUPER")),
        "Meta" | "META" => Some((ModKind::Meta, "META")),
        "Win" | "WIN" => Some((ModKind::Win, "WIN")),
        "Hyper" | "HYPER" => Some((ModKind::Hyper, "HYPER")),
        _ => None,
    }
}

/// Standalone keys that need no modifier. Rejects uppercase SQL/HTTP verbs (`DELETE`, `RETURN`,
/// `TAB`, `SPACE`, `ENTER`, `DEL`, `ESCAPE`), lowercase identifiers (`esc`, `tab`, `space`),
/// ambiguous TitleCase nouns (`Tab`, `Enter`, `Return`, `Delete`, `Del`, `Space`, `Escape`),
/// `F1`..`F24`, bare arrows/space markers (`→`, `␣`), and repeated glyph runs (`⌘⌘⌘`, `→→→`).
fn parse_standalone_key(s: &str) -> Option<Vec<String>> {
    if s.is_empty() {
        return None;
    }
    if s.chars().all(is_mod_glyph) {
        let mut seen = 0u8;
        let mut caps = Vec::new();
        for ch in s.chars() {
            if !push_mod(&mut seen, mod_glyph_kind(ch)?) {
                return None;
            }
            caps.push(ch.to_string());
        }
        return Some(caps);
    }
    let mut chars = s.chars();
    if let (Some(ch), None) = (chars.next(), chars.next())
        && rune::text::is_keyboard_symbol(ch)
    {
        return Some(vec![s.to_owned()]);
    }
    let cap = match s {
        "Esc" => "ESC",
        "Backspace" => "BACKSPACE",
        "PgUp" => "PGUP",
        "PgDn" => "PGDN",
        "Page Up" => "PAGE UP",
        "Page Down" => "PAGE DOWN",
        "Caps Lock" => "CAPS LOCK",
        _ => return None,
    };
    Some(vec![cap.to_owned()])
}

/// Key token allowed as the final key of a modifier chord (`⌘K`, `Ctrl+C`, `⌥F12`, `⌘Space`).
fn parse_chord_key(s: &str) -> Option<String> {
    if s.is_empty() {
        return None;
    }
    let mut chars = s.chars();
    if let (Some(ch), None) = (chars.next(), chars.next()) {
        if ch.is_control() || ch.is_whitespace() || is_mod_glyph(ch) {
            return None;
        }
        if ch.is_ascii_alphanumeric() || is_chord_punct_key(ch) || is_key_symbol(ch) {
            return Some(ch.to_ascii_uppercase().to_string());
        }
        return None;
    }
    if let Some(fk) = parse_f_key(s, true) {
        return Some(fk.to_owned());
    }
    if !s.is_ascii() || s.len() > 16 {
        return None;
    }
    let mut lower_buf = [0u8; 16];
    for (dst, &src) in lower_buf.iter_mut().zip(s.as_bytes()) {
        *dst = src.to_ascii_lowercase();
    }
    let lower = std::str::from_utf8(&lower_buf[..s.len()]).ok()?;
    let cap = match lower {
        "esc" => "ESC",
        "escape" => "ESCAPE",
        "tab" => "TAB",
        "enter" => "ENTER",
        "return" => "RETURN",
        "space" | "spacebar" => "SPACE",
        "backspace" => "BACKSPACE",
        "bksp" => "BKSP",
        "delete" => "DELETE",
        "del" => "DEL",
        "insert" => "INSERT",
        "ins" => "INS",
        "home" => "HOME",
        "end" => "END",
        "pgup" => "PGUP",
        "pgdn" => "PGDN",
        "pageup" => "PAGEUP",
        "pagedown" => "PAGEDOWN",
        "page up" => "PAGE UP",
        "page down" => "PAGE DOWN",
        "capslock" => "CAPSLOCK",
        "caps lock" => "CAPS LOCK",
        "up" | "arrowup" => "↑",
        "down" | "arrowdown" => "↓",
        "left" | "arrowleft" => "←",
        "right" | "arrowright" => "→",
        "pause" => "PAUSE",
        "break" => "BREAK",
        "prtsc" => "PRTSC",
        "printscreen" => "PRINT SCREEN",
        "menu" | "contextmenu" => "MENU",
        "plus" => "+",
        "minus" => "-",
        "equal" | "equals" => "=",
        "comma" => ",",
        "period" => ".",
        "slash" => "/",
        "backslash" => "\\",
        "backquote" | "backtick" => "`",
        _ => return None,
    };
    Some(cap.to_owned())
}

/// Splits `s` on `sep` (`'+'` or `'-'`), allowing the *opposite* sign as a final key (`"Ctrl+-"`,
/// `"Ctrl-+"`) while rejecting trailing `++` and `--` increment/decrement forms.
fn split_chord_sep(s: &str, sep: char) -> Option<Vec<&str>> {
    let mut out = Vec::new();
    let mut rest = s;
    let other = if sep == '+' { "-" } else { "+" };
    while let Some((head, tail)) = rest.split_once(sep) {
        if head.is_empty() || tail.is_empty() {
            return None;
        }
        out.push(head);
        if tail == other {
            out.push(tail);
            return Some(out);
        }
        rest = tail;
    }
    if rest.is_empty() {
        return None;
    }
    out.push(rest);
    (out.len() >= 2).then_some(out)
}

fn is_ambiguous_option_chord(mods: &[&str], last: &str) -> bool {
    mods.len() == 1
        && matches!(mods[0], "Option" | "OPTION")
        && last.len() == 1
        && last.as_bytes()[0].is_ascii_alphanumeric()
}

/// Parses one chord token (no spaces, except normalized `"Page Up"` / `"Page Down"` / `"Caps Lock"`).
/// Returns `(caps, has_modifier)`.
fn parse_single_chord(part: &str) -> Option<(Vec<String>, bool)> {
    if let Some(standalone) = parse_standalone_key(part) {
        let has_mod = part.chars().any(is_mod_glyph);
        return Some((standalone, has_mod));
    }

    // Peel leading Apple modifier glyphs (`⌘⇧K`, `⌥⌘K`, `⌘⏎`, `⌘+⇧+K`, `⌘-K`, `⌘+`, `⌘-`).
    if part.chars().next().is_some_and(is_mod_glyph) {
        let mut seen = 0u8;
        let mut caps = Vec::new();
        let mut rest = part;
        while let Some(ch) = rest.chars().next().filter(|&c| is_mod_glyph(c)) {
            if !push_mod(&mut seen, mod_glyph_kind(ch)?) {
                return None;
            }
            caps.push(ch.to_string());
            rest = &rest[ch.len_utf8()..];
            if let Some(sep) = rest.chars().next().filter(|&c| c == '+' || c == '-') {
                let after = &rest[1..];
                if !after.is_empty() {
                    if after.len() == 1 && after.starts_with(sep) {
                        return None;
                    }
                    rest = after;
                }
            }
        }
        if rest.is_empty() {
            return Some((caps, true));
        }
        let key = parse_chord_key(rest)?;
        caps.push(key);
        return Some((caps, true));
    }

    // Use the first `'+'` or `'-'` as the chord delimiter so `Ctrl-+` splits on `'-'`.
    let sep = part.bytes().find(|&b| b == b'+' || b == b'-')? as char;
    let first = part.split_once(sep)?.0;
    parse_mod_word(first)?;
    let pieces = split_chord_sep(part, sep)?;
    let (last, mods) = pieces.split_last()?;
    if is_ambiguous_option_chord(mods, last) {
        return None;
    }
    let mut seen = 0u8;
    let mut caps = Vec::with_capacity(pieces.len());
    for &m in mods {
        let (kind, label) = parse_mod_word(m)?;
        if !push_mod(&mut seen, kind) {
            return None;
        }
        caps.push(label.to_owned());
    }
    caps.push(parse_chord_key(last)?);
    Some((caps, true))
}

fn ends_with_sep_word(w: &str, word: &str) -> bool {
    let Some(prefix_len) = w.len().checked_sub(word.len()) else { return false };
    let Some((prefix, tail)) = w.split_at_checked(prefix_len) else { return false };
    if !tail.eq_ignore_ascii_case(word) {
        return false;
    }
    prefix.is_empty()
        || prefix.ends_with(['+', '-'])
        || prefix.chars().last().is_some_and(is_mod_glyph)
}

/// Splits whitespace-separated tokens while keeping `"Page Up"`, `"Page Down"`, and `"Caps Lock"`
/// intact (standalone or at the tail of `Ctrl+Page Up`, `Ctrl-Page Up`, `⌘Page Up`).
fn split_shortcut_parts(raw: &str) -> Vec<Cow<'_, str>> {
    let mut words = raw.split_whitespace().peekable();
    let mut parts = Vec::with_capacity(4);
    while let Some(w) = words.next() {
        if let Some(&next) = words.peek() {
            let tail_page = ends_with_sep_word(w, "page");
            let tail_caps = ends_with_sep_word(w, "caps");
            if (tail_page && (next.eq_ignore_ascii_case("up") || next.eq_ignore_ascii_case("down")))
                || (tail_caps && next.eq_ignore_ascii_case("lock"))
            {
                let mut joined = String::with_capacity(w.len() + 1 + next.len());
                joined.push_str(w);
                joined.push(' ');
                joined.push_str(next);
                parts.push(Cow::Owned(joined));
                words.next();
                continue;
            }
        }
        parts.push(Cow::Borrowed(w));
    }
    parts
}

/// Parses `raw` into per-stroke keycap labels when `raw` is *exclusively* a keyboard shortcut
/// (returning `None` for mixed spans like `"⌘⇧K › Composer chrome"`, identifiers, numbers, CLI
/// flags, keywords, arithmetic like `shift++`/`mod+1`, or prose labels like `"Option A"`).
pub(in crate::markdown) fn parse_shortcut_strokes(raw: &str) -> Option<Vec<Vec<String>>> {
    if raw.is_empty()
        || raw.len() > 48
        || raw.trim() != raw
        || raw.bytes().any(|b| matches!(b, b'\n' | b'\r' | b'\t'))
    {
        return None;
    }

    if !raw.chars().any(char::is_whitespace) {
        return parse_single_chord(raw).map(|(caps, _)| vec![caps]);
    }

    let parts = split_shortcut_parts(raw);
    if parts.is_empty() {
        return None;
    }
    if parts.len() == 1 {
        return parse_single_chord(&parts[0]).map(|(caps, _)| vec![caps]);
    }

    // Spaced single chord (`⌘ K`, `⌥ ⌘ K`, `⌥ ↑`, `Ctrl Shift B`, `Cmd Shift P`).
    // Word-modifier spaced chords must lead with a modifier glyph or `Ctrl`/`Cmd` so prose labels
    // like `Option A` stay inline code.
    let first = parts[0].as_ref();
    let spaced_lead_ok = first.chars().all(is_mod_glyph)
        || matches!(first, "Ctrl" | "CTRL" | "Control" | "CONTROL" | "Cmd" | "CMD" | "Command" | "COMMAND");
    if spaced_lead_ok
        && let Some((last, mods)) = parts.split_last()
        && let Some(key) = parse_chord_key(last)
    {
        let mut seen = 0u8;
        let mut caps = Vec::with_capacity(parts.len());
        let mut all_mods = true;
        for m in mods {
            if m.chars().all(is_mod_glyph) {
                for ch in m.chars() {
                    if let Some(kind) = mod_glyph_kind(ch)
                        && push_mod(&mut seen, kind)
                    {
                        caps.push(ch.to_string());
                    } else {
                        all_mods = false;
                        break;
                    }
                }
            } else if let Some((kind, word)) = parse_mod_word(m)
                && push_mod(&mut seen, kind)
            {
                caps.push(word.to_owned());
            } else {
                all_mods = false;
            }
            if !all_mods {
                break;
            }
        }
        if all_mods && !caps.is_empty() {
            caps.push(key);
            return Some(vec![caps]);
        }
    }

    // Multi-stroke chord sequence (`⌘K ⌘S`, `Ctrl+K Ctrl+C`), up to 3 strokes, each requiring a modifier.
    if parts.len() <= 3 {
        let mut out = Vec::with_capacity(parts.len());
        for p in &parts {
            let (caps, has_mod) = parse_single_chord(p)?;
            if !has_mod || caps.len() < 2 {
                return None;
            }
            out.push(caps);
        }
        if !out.is_empty() {
            return Some(out);
        }
    }

    None
}

#[derive(Clone, Copy)]
struct CapGeom {
    side: f32,
    pad_x: f32,
    radius: f32,
    gap: f32,
    stroke_gap: f32,
    outer_pad: f32,
    font: TextStyle,
}

fn cap_geom(s: &MarkdownStyle, text_font: TextStyle) -> CapGeom {
    let ratio = (text_font.size / 14.0).clamp(0.75, 2.0);
    let side = (17.0 * ratio).round().max(12.0);
    let pad_x = (4.5 * ratio * 2.0).round() * 0.5;
    let radius = (4.0 * ratio * 2.0).round() * 0.5;
    let gap = (2.5 * ratio * 2.0).round() * 0.5;
    let stroke_gap = (7.0 * ratio * 2.0).round() * 0.5;
    let outer_pad = 1.0;
    let label_size = (10.5 * ratio * 4.0).round() * 0.25;
    let font = TextStyle {
        family: s.body.family,
        ..TextStyle::new(label_size, 530.0)
            .lh(label_size)
            .tracking(0.05 * ratio)
            .features("\"tnum\", \"lnum\"")
    };
    CapGeom { side, pad_x, radius, gap, stroke_gap, outer_pad, font }
}

fn cap_width(label: &str, g: CapGeom) -> f32 {
    let mut chars = label.chars();
    if chars.next().is_none() || chars.next().is_none() {
        g.side
    } else {
        let w = rune::text::measure(label, &[], g.font, None).0;
        let text_w = if w.is_finite() { w.max(0.0) } else { 0.0 };
        (((text_w + 2.0 * g.pad_x) * 2.0).ceil() * 0.5).max(g.side)
    }
}

fn stroke_width(caps: &[String], g: CapGeom) -> f32 {
    if caps.is_empty() {
        return 0.0;
    }
    let caps_w: f32 = caps.iter().map(|c| cap_width(c, g)).sum();
    caps_w + g.gap * (caps.len() - 1) as f32
}

fn chord_box_width(strokes: &[Vec<String>], g: CapGeom) -> f32 {
    if strokes.is_empty() {
        return 0.0;
    }
    let strokes_w: f32 = strokes.iter().map(|s| stroke_width(s, g)).sum();
    strokes_w + g.stroke_gap * (strokes.len() - 1) as f32 + 2.0 * g.outer_pad
}

fn optical_offset(label: &str, style: TextStyle) -> (f32, f32) {
    let mut chars = label.chars();
    if !matches!((chars.next(), chars.next()), (Some(c), None) if !c.is_whitespace()) {
        return (0.0, 0.0);
    }
    let ratio = style.size / 11.0;
    let Some(ink) = rune::text::ink(label, style) else {
        return fallback_offset(label, ratio);
    };
    let (w, h) = rune::text::measure(label, &[], style, None);
    let [cx, cy] = ink.centre();
    let x = match label {
        "↑" | "↓" => cx,
        _ => ink.optical(HORIZONTAL_PULL)[0],
    };
    let dx = w * 0.5 - x;
    let raw_dy = h * 0.5 - cy;
    let dy = match label {
        "," | "." | ";" => raw_dy.clamp(-1.25 * ratio, 0.0),
        "'" | "\"" => raw_dy.clamp(0.0, 1.75 * ratio),
        _ => raw_dy,
    };
    (dx, dy)
}

fn fallback_offset(label: &str, ratio: f32) -> (f32, f32) {
    let dy = match label {
        "`" => 3.5,
        "⌃" | "^" => 2.0,
        "'" | "\"" => 1.75,
        "⏎" | "↵" | "⇧" => 0.5,
        "←" | "→" | "[" | "]" | "/" | "\\" | "-" => -0.5,
        "+" | "=" => -0.75,
        "~" | ":" => -1.0,
        "," | "." | ";" => -1.25,
        _ => 0.0,
    };
    (0.0, dy * ratio)
}

fn push_pad_conceal(text: &str, pad_range: &Option<Range<usize>>, out: &mut Vec<Range<usize>>) {
    let Some(r) = pad_range else { return };
    if let Some(slice) = text.get(r.clone())
        && let Some(rel) = slice.find(PAD)
    {
        out.push(r.start + rel..r.start + rel + PAD.len());
    }
}

fn pick_highlight<'a>(highlights: &'a [(TextHighlight, u8)], range: &Range<usize>) -> Option<&'a TextHighlight> {
    let mut best: Option<(&'a TextHighlight, u8)> = None;
    for (th, rank) in highlights {
        if (th.start as usize) < range.end && range.start < (th.end as usize)
            && best.is_none_or(|(_, br)| *rank >= br)
        {
            best = Some((th, *rank));
        }
    }
    best.map(|(th, _)| th)
}

fn build_cap_el(
    cap: &str,
    flat_idx: usize,
    g: CapGeom,
    fill: Color,
    ink: Color,
    hl_ring: Option<(Color, f32)>,
    border: Option<Color>,
    struck: bool,
) -> El {
    let w = cap_width(cap, g);
    let (dx, dy) = optical_offset(cap, g.font);
    const CAP_KEYS: [&str; 8] = ["k0", "k1", "k2", "k3", "k4", "k5", "k6", "k7"];
    let cap_row = if let Some(&k) = CAP_KEYS.get(flat_idx) {
        row().key(k)
    } else {
        row().key(format!("k{flat_idx}"))
    };
    let mut cap_el = cap_row
        .w(w)
        .h(g.side)
        .center()
        .radius(g.radius)
        .fill(fill);
    if let Some((rc, rw)) = hl_ring {
        cap_el = cap_el.box_shadow(Shadow {
            spread: rw.max(0.5),
            color: rc,
            inset: true,
            ..Shadow::default()
        });
    } else if let Some(bc) = border {
        cap_el = cap_el.box_shadow(Shadow {
            spread: 0.5,
            color: bc,
            inset: true,
            ..Shadow::default()
        });
    }
    let mut label = text(cap.to_owned()).font(g.font).color(ink).offset(dx, dy);
    if struck {
        label = label.strike(0, cap.len(), None);
    }
    cap_el.child(label)
}

impl Renderer<'_> {
    /// Unlinked, closed shortcut-only `Style::Code` spans in `resolved` when
    /// [`MarkdownStyle::shortcut_keycaps`] is enabled.
    pub(in crate::markdown) fn shortcut_hits(&self, resolved: &Inline) -> Vec<ShortcutHit> {
        if !self.s.shortcut_keycaps || !resolved.spans.iter().any(|s| s.2 == Style::Code) {
            return Vec::new();
        }
        let code_ranges = self.code_link_ranges(resolved);
        let mut out = Vec::new();
        for &(a32, b32, st) in &resolved.spans {
            if st != Style::Code || a32 >= b32 {
                continue;
            }
            let (a, b) = (a32 as usize, b32 as usize);
            if resolved.links.iter().any(|&(la, lb, _)| la <= a && b <= lb)
                || self.code_link_color_in(a, b, &code_ranges, &resolved.links).is_some()
            {
                continue;
            }
            let lead_pad = resolved
                .spans
                .iter()
                .find(|s| s.2 == Style::CodePad && s.1 == a32)
                .map(|s| s.0 as usize..s.1 as usize);
            let trail_pad = resolved
                .spans
                .iter()
                .find(|s| s.2 == Style::CodePad && s.0 == b32)
                .map(|s| s.0 as usize..s.1 as usize);
            // While streaming, an unclosed trailing code span has its closing pad stripped by
            // `stream::drop_closing_pad`; wait for the closing backtick so a span like
            // `` `⌘⇧K › Composer chrome` `` never flashes as keycaps mid-token.
            if self.streaming && trail_pad.is_none() && b >= resolved.text.len() {
                continue;
            }
            let Some(raw) = resolved.text.get(a..b) else { continue };
            let Some(strokes) = parse_shortcut_strokes(raw) else { continue };
            out.push(ShortcutHit { code_range: a..b, lead_pad, trail_pad, strokes });
        }
        out
    }

    /// Replaces each shortcut span's authored bytes with a zero-advance `U+2060` placeholder and
    /// conceals its narrow padding spaces (preserving zero-width `LRI`/`PDI` isolates and break
    /// opportunities so copy, partial selection, Find highlight reads, and RTL isolation keep
    /// exact source coordinates), mounting an in-flow keycap group in its place.
    pub(in crate::markdown) fn with_shortcuts(
        &self,
        mut e: El,
        hits: &[ShortcutHit],
        resolved: &Inline,
        highlights: &[(TextHighlight, u8)],
        font: TextStyle,
        color: Color,
    ) -> El {
        if hits.is_empty() {
            return e;
        }
        let g = cap_geom(self.s, font);
        let base_fill = self.s.code_bg;
        let base_ink = self
            .s
            .inline_code_text
            .or(self.flow.get().ink)
            .unwrap_or(color);
        let border = self.s.shortcut_border;
        let mut concealed = Vec::with_capacity(hits.len() * 2);
        let mut replacements = Vec::with_capacity(hits.len());
        for (idx, hit) in hits.iter().enumerate() {
            push_pad_conceal(&resolved.text, &hit.lead_pad, &mut concealed);
            replacements.push((hit.code_range.clone(), PLACEHOLDER));
            push_pad_conceal(&resolved.text, &hit.trail_pad, &mut concealed);

            let matched_hl = pick_highlight(highlights, &hit.code_range);
            let (fill, ink, hl_ring) = match matched_hl {
                Some(th) => (th.bg, th.fg.unwrap_or(base_ink), th.ring),
                None => (base_fill, base_ink, None),
            };
            let struck = resolved
                .spans
                .iter()
                .any(|&(sa, sb, st)| st == Style::Strike && (sa as usize) < hit.code_range.end && hit.code_range.start < (sb as usize));

            let box_w = chord_box_width(&hit.strokes, g);
            let slot = InlineBox::new(box_w, g.side).align(InlineAlign::TextCenter);
            let base_group = row()
                .key(format!("sc{idx}"))
                .transition(rune::Transition::none())
                .dir(rune::Direction::Ltr)
                .px(g.outer_pad)
                .center_y()
                .inert()
                .a11y_hidden();
            let group = if hit.strokes.len() == 1 {
                base_group.gap(g.gap).children(
                    hit.strokes[0]
                        .iter()
                        .enumerate()
                        .map(|(i, cap)| build_cap_el(cap, i, g, fill, ink, hl_ring, border, struck)),
                )
            } else {
                let mut flat_i = 0usize;
                base_group.gap(g.stroke_gap).children(hit.strokes.iter().enumerate().map(|(si, stroke)| {
                    let caps: Vec<El> = stroke
                        .iter()
                        .map(|cap| {
                            let el = build_cap_el(cap, flat_i, g, fill, ink, hl_ring, border, struck);
                            flat_i += 1;
                            el
                        })
                        .collect();
                    const STROKE_KEYS: [&str; 3] = ["s0", "s1", "s2"];
                    let stroke_row = if let Some(&k) = STROKE_KEYS.get(si) {
                        row().key(k)
                    } else {
                        row().key(format!("s{si}"))
                    };
                    stroke_row.gap(g.gap).center_y().children(caps)
                }))
            };
            e = e.inline(hit.code_range.start, slot, group);
        }
        e = e.replace_ranges(replacements);
        if !concealed.is_empty() {
            e = e.conceal(concealed);
        }
        e
    }

    /// Adjusts table cell `(min, max)` content widths for shortcut spans rendered as keycap chips.
    pub(in crate::markdown) fn shortcut_content_widths(
        &self,
        resolved: &Inline,
        spans: &[Span],
        hits: &[ShortcutHit],
        font: TextStyle,
        (min, max): (f32, f32),
    ) -> (f32, f32) {
        if hits.is_empty() {
            return (min, max);
        }
        let g = cap_geom(self.s, font);
        let mut max = max;
        let mut widest = 0.0f32;
        for hit in hits {
            let full = hit.full_range();
            let text_w = resolved.text.get(full.clone()).map_or(0.0, |t| {
                let (fs, fe) = (full.start as u32, full.end as u32);
                let sub: Vec<Span> = spans
                    .iter()
                    .filter(|sp| sp.start < fe && fs < sp.end)
                    .map(|sp| Span {
                        start: sp.start.max(fs) - fs,
                        end: sp.end.min(fe) - fs,
                        ..sp.clone()
                    })
                    .collect();
                rune::text::measure(t, &sub, font, None).0
            });
            let box_w = chord_box_width(&hit.strokes, g);
            max += box_w - text_w;
            widest = widest.max(box_w);
        }
        let max = max.max(widest);
        (min.min(max).max(widest), max)
    }
}

#[cfg(test)]
#[path = "shortcuts_tests.rs"]
mod tests;