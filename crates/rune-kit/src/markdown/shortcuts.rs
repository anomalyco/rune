//! Shortcut-only inline code spans (`` `⌘⇧K` ``, `` `⌥⌘K` ``, `` `⌘⏎` ``, `` `Esc` ``,
//! `` `Ctrl+Shift+P` ``) rendered as Compact Square inline keycaps while preserving the original
//! authored shortcut text for selection, copy, search, and accessibility.

use rune::{InlineAlign, InlineBox, OpticalSize, Shadow};

use super::*;

const HORIZONTAL_PULL: f32 = 0.3;

pub(in crate::markdown) struct ShortcutHit {
    pub(in crate::markdown) code_range: Range<usize>,
    pub(in crate::markdown) lead_pad: Option<Range<usize>>,
    pub(in crate::markdown) trail_pad: Option<Range<usize>>,
    pub(in crate::markdown) caps: Vec<String>,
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

fn is_mod_glyph(ch: char) -> bool {
    matches!(ch, '⌃' | '⌥' | '⇧' | '⌘')
}

fn is_arrow_glyph(ch: char) -> bool {
    matches!(ch, '←' | '→' | '↑' | '↓' | '↖' | '↘')
}

fn is_key_symbol(ch: char) -> bool {
    is_mod_glyph(ch)
        || is_arrow_glyph(ch)
        || matches!(
            ch,
            '⏎' | '↩' | '↵' | '⌫' | '⌦' | '⎋' | '⇥' | '⇤' | '⇪' | '⇞' | '⇟' | '⌤' | '⌧' | '⏏' | '␣'
        )
}

/// Parses `"F1"`..`"F24"` (or `"f1"`..`"f24"` when `allow_lower` is true inside a modifier chord).
fn parse_f_key(s: &str, allow_lower: bool) -> Option<String> {
    let digits = s
        .strip_prefix('F')
        .or_else(|| allow_lower.then(|| s.strip_prefix('f')).flatten())?;
    if digits.is_empty() || digits.starts_with(['0', '+']) {
        return None;
    }
    let n: u8 = digits.parse().ok()?;
    (1..=24).contains(&n).then(|| format!("F{n}"))
}

/// Canonical display label for a modifier word (`"ctrl"` -> `"CTRL"`, `"cmd"` -> `"CMD"`).
/// When `hyphen_safe_only` is true (for `'-'`-joined chords), ambiguous prefixes that collide with
/// English/code identifiers (`opt-in`, `mod-rs`, `meta-a`, `win-a`, `super-fast`, `shift-left`)
/// require explicit capitalization or `+` separators.
fn parse_mod_word(s: &str, hyphen_safe_only: bool) -> Option<&'static str> {
    if s.chars().count() == 1 {
        return match s {
            "⌃" => Some("⌃"),
            "⌥" => Some("⌥"),
            "⇧" => Some("⇧"),
            "⌘" => Some("⌘"),
            _ => None,
        };
    }
    let lower = s.to_ascii_lowercase();
    if hyphen_safe_only {
        return match lower.as_str() {
            "ctrl" => Some("CTRL"),
            "control" => Some("CONTROL"),
            "cmd" => Some("CMD"),
            "command" => Some("COMMAND"),
            "alt" => Some("ALT"),
            "option" if s.starts_with('O') => Some("OPTION"),
            "shift" if s.starts_with('S') => Some("SHIFT"),
            "super" if s.starts_with('S') => Some("SUPER"),
            _ => None,
        };
    }
    match lower.as_str() {
        "ctrl" => Some("CTRL"),
        "control" => Some("CONTROL"),
        "cmd" => Some("CMD"),
        "command" => Some("COMMAND"),
        "alt" => Some("ALT"),
        "opt" => Some("OPT"),
        "option" => Some("OPTION"),
        "shift" => Some("SHIFT"),
        "super" => Some("SUPER"),
        "meta" => Some("META"),
        "win" => Some("WIN"),
        "mod" => Some("MOD"),
        "hyper" => Some("HYPER"),
        _ => None,
    }
}

/// Standalone named keys that need no modifier. Excludes lowercase programming keywords (`return`,
/// `delete`, `del`, `tab`, `space`, `super`, `mod`) and type names (`Option`) so code references
/// stay inline code boxes.
fn parse_standalone_key(s: &str) -> Option<Vec<String>> {
    if s.is_empty() {
        return None;
    }
    if s.chars().all(is_mod_glyph) || s.chars().all(is_arrow_glyph) {
        return Some(s.chars().map(|c| c.to_string()).collect());
    }
    if s.chars().count() == 1 && s.chars().next().is_some_and(is_key_symbol) {
        return Some(vec![s.to_owned()]);
    }
    if let Some(fk) = parse_f_key(s, false) {
        return Some(vec![fk]);
    }
    let cap = match s {
        "Esc" | "esc" | "ESC" => "ESC",
        "Escape" | "ESCAPE" => "ESCAPE",
        "Tab" | "TAB" => "TAB",
        "Enter" | "ENTER" => "ENTER",
        "Return" | "RETURN" => "RETURN",
        "Backspace" | "BACKSPACE" => "BACKSPACE",
        "Bksp" | "BKSP" => "BKSP",
        "Delete" | "DELETE" => "DELETE",
        "Del" | "DEL" => "DEL",
        "Space" | "SPACE" | "Spacebar" => "SPACE",
        "PgUp" | "PGUP" => "PGUP",
        "PgDn" | "PGDN" => "PGDN",
        "PageUp" => "PAGEUP",
        "PageDown" => "PAGEDOWN",
        "Page Up" => "PAGE UP",
        "Page Down" => "PAGE DOWN",
        "CapsLock" => "CAPSLOCK",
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
    if s.chars().count() == 1 {
        let ch = s.chars().next()?;
        if ch.is_control() || ch.is_whitespace() {
            return None;
        }
        if is_key_symbol(ch) || ch.is_ascii_graphic() {
            return Some(s.to_uppercase());
        }
        return None;
    }
    if let Some(fk) = parse_f_key(s, true) {
        return Some(fk);
    }
    let lower = s.to_ascii_lowercase();
    let cap = match lower.as_str() {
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

/// Splits `s` on `sep` (`'+'` or `'-'`), preserving a trailing `sep` key (`"Ctrl++"`, `"Ctrl+-"`).
fn split_chord_sep(s: &str, sep: char) -> Option<Vec<&str>> {
    let mut out = Vec::new();
    let mut rest = s;
    while let Some((head, tail)) = rest.split_once(sep) {
        if head.is_empty() {
            return None;
        }
        out.push(head);
        if tail.is_empty() {
            return None;
        }
        if tail == "+" || tail == "-" {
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

/// Parses one chord token (no spaces, except normalized `"Page Up"` / `"Page Down"` / `"Caps Lock"`).
/// Returns `(caps, has_modifier)`.
fn parse_single_chord(part: &str) -> Option<(Vec<String>, bool)> {
    if let Some(standalone) = parse_standalone_key(part) {
        let has_mod = part.chars().any(is_mod_glyph);
        return Some((standalone, has_mod));
    }

    // Peel leading Apple modifier glyphs (`⌘⇧K`, `⌥⌘K`, `⌘⏎`, `⌘+⇧+K`, `⌘-K`, `⌘+`, `⌘-`).
    if part.chars().next().is_some_and(is_mod_glyph) {
        let mut caps = Vec::new();
        let mut rest = part;
        while let Some(ch) = rest.chars().next().filter(|&c| is_mod_glyph(c)) {
            caps.push(ch.to_string());
            rest = &rest[ch.len_utf8()..];
            if let Some(after_sep) = rest.strip_prefix(['+', '-'])
                && !after_sep.is_empty()
            {
                rest = after_sep;
            }
        }
        if rest.is_empty() {
            return Some((caps, true));
        }
        let key = parse_chord_key(rest)?;
        caps.push(key);
        return Some((caps, true));
    }

    if part.contains('+') {
        let pieces = split_chord_sep(part, '+')?;
        let (last, mods) = pieces.split_last()?;
        let mut caps = Vec::with_capacity(pieces.len());
        for &m in mods {
            caps.push(parse_mod_word(m, false)?.to_owned());
        }
        caps.push(parse_chord_key(last)?);
        return Some((caps, true));
    }

    if part.contains('-') {
        let pieces = split_chord_sep(part, '-')?;
        let (last, mods) = pieces.split_last()?;
        let mut caps = Vec::with_capacity(pieces.len());
        for (i, &m) in mods.iter().enumerate() {
            caps.push(parse_mod_word(m, i == 0)?.to_owned());
        }
        caps.push(parse_chord_key(last)?);
        return Some((caps, true));
    }

    None
}

/// Splits whitespace-separated tokens while keeping `"Page Up"`, `"Page Down"`, and `"Caps Lock"`
/// intact (both standalone and at the tail of `Ctrl+Page Up`).
fn split_shortcut_parts(raw: &str) -> Vec<String> {
    let words: Vec<&str> = raw.split_whitespace().collect();
    let mut parts = Vec::with_capacity(words.len());
    let mut i = 0;
    while i < words.len() {
        let w = words[i];
        if let Some(&next) = words.get(i + 1) {
            let tail_page = w.eq_ignore_ascii_case("page") || w.to_ascii_lowercase().ends_with("+page");
            let tail_caps = w.eq_ignore_ascii_case("caps") || w.to_ascii_lowercase().ends_with("+caps");
            if (tail_page && (next.eq_ignore_ascii_case("up") || next.eq_ignore_ascii_case("down")))
                || (tail_caps && next.eq_ignore_ascii_case("lock"))
            {
                parts.push(format!("{w} {next}"));
                i += 2;
                continue;
            }
        }
        parts.push(w.to_owned());
        i += 1;
    }
    parts
}

/// Parses `raw` into individual keycap labels when `raw` is *exclusively* a keyboard shortcut
/// (returning `None` for mixed spans like `"⌘⇧K › Composer chrome"`, identifiers, numbers, CLI
/// flags, keywords, or prose phrases like `"Option A"`).
pub(in crate::markdown) fn parse_shortcut_caps(raw: &str) -> Option<Vec<String>> {
    if raw.is_empty()
        || raw.len() > 48
        || raw.trim() != raw
        || raw.chars().any(|c| matches!(c, '\n' | '\r' | '\t'))
    {
        return None;
    }

    let parts = split_shortcut_parts(raw);
    if parts.is_empty() {
        return None;
    }
    if parts.len() == 1 {
        return parse_single_chord(&parts[0]).map(|(caps, _)| caps);
    }

    // Spaced single chord (`⌘ K`, `⌥ ⌘ K`, `⌥ ↑`, `Ctrl Shift B`, `Cmd Shift P`).
    // Word-modifier spaced chords must lead with a modifier glyph or `Ctrl`/`Cmd` so prose labels
    // like `Option A` stay inline code.
    let first = parts[0].as_str();
    let spaced_lead_ok = first.chars().all(is_mod_glyph)
        || matches!(first, "Ctrl" | "Control" | "Cmd" | "Command");
    if spaced_lead_ok
        && let Some((last, mods)) = parts.split_last()
        && let Some(key) = parse_chord_key(last)
    {
        let mut caps = Vec::with_capacity(parts.len());
        let mut all_mods = true;
        for m in mods {
            if m.chars().all(is_mod_glyph) {
                caps.extend(m.chars().map(|c| c.to_string()));
            } else if let Some(word) = parse_mod_word(m, false) {
                caps.push(word.to_owned());
            } else {
                all_mods = false;
                break;
            }
        }
        if all_mods && !caps.is_empty() {
            caps.push(key);
            return Some(caps);
        }
    }

    // Multi-stroke chord sequence (`⌘K ⌘S`, `Ctrl+K Ctrl+C`), up to 3 strokes, each requiring a modifier.
    if parts.len() <= 3 {
        let mut out = Vec::new();
        for p in &parts {
            let (caps, has_mod) = parse_single_chord(p)?;
            if !has_mod || caps.len() < 2 {
                return None;
            }
            out.extend(caps);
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
    outer_pad: f32,
    font: TextStyle,
}

fn cap_geom(s: &MarkdownStyle, text_font: TextStyle) -> CapGeom {
    let ratio = (text_font.size / 14.0).clamp(0.75, 2.0);
    let side = (17.0 * ratio).round().max(12.0);
    let pad_x = (4.5 * ratio * 2.0).round() * 0.5;
    let radius = (4.0 * ratio * 2.0).round() * 0.5;
    let gap = (2.5 * ratio * 2.0).round() * 0.5;
    let outer_pad = 1.0;
    let label_size = (10.5 * ratio * 4.0).round() * 0.25;
    let font = TextStyle {
        family: s.body.family,
        ..TextStyle::new(label_size, 530.0)
            .lh(label_size)
            .tracking(0.05 * ratio)
            .features("\"tnum\", \"lnum\"")
    };
    CapGeom { side, pad_x, radius, gap, outer_pad, font }
}

fn cap_width(label: &str, g: CapGeom) -> f32 {
    if label.chars().count() <= 1 {
        g.side
    } else {
        let w = rune::text::measure(label, &[], g.font, None).0;
        let text_w = if w.is_finite() { w.max(0.0) } else { 0.0 };
        (((text_w + 2.0 * g.pad_x) * 2.0).ceil() * 0.5).max(g.side)
    }
}

fn chord_box_width(caps: &[String], g: CapGeom) -> f32 {
    if caps.is_empty() {
        return 0.0;
    }
    let caps_w: f32 = caps.iter().map(|c| cap_width(c, g)).sum();
    caps_w + g.gap * (caps.len() - 1) as f32 + 2.0 * g.outer_pad
}

fn optical_offset(label: &str, style: TextStyle) -> (f32, f32) {
    if label.chars().count() != 1 || label.trim().is_empty() {
        return (0.0, 0.0);
    }
    let ratio = style.size / 11.0;
    let Some(ink) = rune::text::ink(label, style) else {
        return fallback_offset(label, ratio);
    };
    let (w, h) = rune::text::measure(label, &[], style, None);
    let scale = 2.0f32;
    let f = scale / 8.0;
    let optical_size = match style.optical_size {
        OpticalSize::Auto => OpticalSize::Fixed(style.size),
        other => other,
    };
    let at_scale = TextStyle {
        size: style.size * f,
        line_height: style.line_height * f,
        tracking: style.tracking * f,
        optical_size,
        ..style
    };
    let baseline = rune::text::ink(label, at_scale)
        .map_or(0.0, |coarse| coarse.mass[1] / f - ink.mass[1]);
    let [cx, cy] = ink.centre();
    let x = match label {
        "↑" | "↓" => cx,
        _ => ink.optical(HORIZONTAL_PULL)[0],
    };
    let dx = w * 0.5 - x;
    let raw_dy = h * 0.5 - (cy + baseline);
    let dy = match label {
        "," | "." | ";" => raw_dy.clamp(-1.25 * ratio, 0.0),
        "'" | "\"" => raw_dy.clamp(0.0, 1.75 * ratio),
        _ => raw_dy,
    };
    let snap = |v: f32| (v * scale).round() / scale;
    (snap(dx), snap(dy))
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

impl Renderer<'_> {
    /// Unlinked, closed shortcut-only `Style::Code` spans in `resolved` when
    /// [`MarkdownStyle::shortcut_keycaps`] is enabled.
    pub(in crate::markdown) fn shortcut_hits(&self, resolved: &Inline) -> Vec<ShortcutHit> {
        if !self.s.shortcut_keycaps || !resolved.spans.iter().any(|s| s.2 == Style::Code) {
            return Vec::new();
        }
        let code_ranges = self.code_link_ranges(resolved);
        let mut out = Vec::new();
        for &(a, b, st) in &resolved.spans {
            if st != Style::Code || a >= b {
                continue;
            }
            if resolved.links.iter().any(|&(la, lb, _)| la <= a && b <= lb)
                || self.code_link_color_in(a, b, &code_ranges, &resolved.links).is_some()
            {
                continue;
            }
            let lead_pad = resolved
                .spans
                .iter()
                .find(|s| s.2 == Style::CodePad && s.1 == a)
                .map(|s| s.0..s.1);
            let trail_pad = resolved
                .spans
                .iter()
                .find(|s| s.2 == Style::CodePad && s.0 == b)
                .map(|s| s.0..s.1);
            // While streaming, an unclosed trailing code span has its closing pad stripped by
            // `stream::drop_closing_pad`; wait for the closing backtick so a span like
            // `` `⌘⇧K › Composer chrome` `` never flashes as keycaps mid-token.
            if self.streaming && trail_pad.is_none() && b >= resolved.text.len() {
                continue;
            }
            let Some(raw) = resolved.text.get(a..b) else { continue };
            let Some(caps) = parse_shortcut_caps(raw) else { continue };
            out.push(ShortcutHit { code_range: a..b, lead_pad, trail_pad, caps });
        }
        out
    }

    /// Conceals the inline code glyphs and narrow padding spaces of each shortcut span in `hits`
    /// (preserving zero-width `LRI`/`PDI` isolates and break opportunities so copy, selection, and
    /// RTL isolation keep exact source coordinates) and mounts an in-flow keycap group in its place.
    pub(in crate::markdown) fn with_shortcuts(
        &self,
        mut e: El,
        hits: &[ShortcutHit],
        resolved: &Inline,
        highlights: &[TextHighlight],
        font: TextStyle,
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
            .unwrap_or(self.s.muted);
        let border = self.s.shortcut_border;
        let mut concealed = Vec::with_capacity(hits.len() * 3);
        for (idx, hit) in hits.iter().enumerate() {
            push_pad_conceal(&resolved.text, &hit.lead_pad, &mut concealed);
            concealed.push(hit.code_range.clone());
            push_pad_conceal(&resolved.text, &hit.trail_pad, &mut concealed);

            let matched_hl = highlights.iter().rfind(|th| {
                (th.start as usize) < hit.code_range.end && hit.code_range.start < (th.end as usize)
            });
            let (fill, ink, hl_ring) = match matched_hl {
                Some(th) => (th.bg, th.fg.unwrap_or(self.s.text), th.ring),
                None => (base_fill, base_ink, None),
            };
            // Keep `TextHighlight::key` (such as `"find-active"`) addressable in `Cx::layout`
            // when the highlight falls inside the concealed shortcut bytes.
            let group_key = matched_hl
                .and_then(|th| {
                    let inside_only = hit.code_range.start <= th.start as usize
                        && (th.end as usize) <= hit.code_range.end;
                    inside_only.then(|| th.key.clone()).flatten()
                })
                .unwrap_or_else(|| format!("sc{idx}"));

            let box_w = chord_box_width(&hit.caps, g);
            let slot = InlineBox::new(box_w, g.side).align(InlineAlign::TextCenter);
            let group = row()
                .key(group_key)
                .transition(rune::Transition::none())
                .dir(rune::Direction::Ltr)
                .px(g.outer_pad)
                .gap(g.gap)
                .center_y()
                .inert()
                .a11y_hidden()
                .children(hit.caps.iter().enumerate().map(|(i, cap)| {
                    let w = cap_width(cap, g);
                    let (dx, dy) = optical_offset(cap, g.font);
                    let mut cap_el = row()
                        .key(format!("k{i}"))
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
                    cap_el.child(text(cap.clone()).font(g.font).color(ink).offset(dx, dy))
                }));
            e = e.inline(hit.code_range.start, slot, group);
        }
        e.conceal(concealed)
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
            let box_w = chord_box_width(&hit.caps, g);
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