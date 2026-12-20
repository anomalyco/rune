//! macOS shortcut hint parsing (`AXMenuItemCmd*`) and modifier normalization
//! (`AXKeyShortcutsValue`).

#![forbid(unsafe_code)]

const MOD_SHIFT: u32 = 1 << 0;
const MOD_OPTION: u32 = 1 << 1;
const MOD_CONTROL: u32 = 1 << 2;
const MOD_NO_COMMAND: u32 = 1 << 3;

/// Parsed single-chord menu shortcut mapped onto macOS `AXMenuItemCmd*` attributes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MacMenuCmd {
    pub(crate) cmd_char: String,
    pub(crate) modifiers: u32,
    pub(crate) glyph: Option<i32>,
}

fn mac_glyph_name(c: char) -> Option<&'static str> {
    match c { '⌘' => Some("Command"), '⌥' => Some("Option"), '⌃' => Some("Control"), '⇧' => Some("Shift"), _ => None }
}

fn lower_ascii<'a>(s: &str, buf: &'a mut [u8; 10]) -> Option<&'a str> {
    if s.len() > buf.len() || !s.is_ascii() { return None; }
    for (dst, &b) in buf.iter_mut().zip(s.as_bytes()) { *dst = b.to_ascii_lowercase(); }
    std::str::from_utf8(&buf[..s.len()]).ok()
}

fn mac_mod_name(tok: &str) -> Option<&'static str> {
    let mut buf = [0u8; 10];
    match lower_ascii(tok, &mut buf)? {
        "cmd" | "command" | "meta" | "super" => Some("Command"),
        "opt" | "option" | "alt" => Some("Option"),
        "ctrl" | "control" => Some("Control"),
        "shift" => Some("Shift"),
        _ => None,
    }
}

fn apply_mod_name(name: &str, modifiers: &mut u32, has_cmd: &mut bool) {
    match name {
        "Command" => *has_cmd = true,
        "Option" => *modifiers |= MOD_OPTION,
        "Control" => *modifiers |= MOD_CONTROL,
        "Shift" => *modifiers |= MOD_SHIFT,
        _ => unreachable!(),
    }
}

fn strip_leading_glyphs<'a>(mut s: &'a str, modifiers: &mut u32, has_cmd: &mut bool) -> &'a str {
    while let Some(c) = s.chars().next() {
        let Some(name) = mac_glyph_name(c) else { break };
        apply_mod_name(name, modifiers, has_cmd);
        s = &s[c.len_utf8()..];
    }
    s
}

fn parse_function_key(lower: &str) -> Option<(String, Option<i32>)> {
    let num = lower.strip_prefix('f')?;
    if num.is_empty() || num.starts_with('0') || !num.bytes().all(|b| b.is_ascii_digit()) { return None; }
    let n = num.parse::<u32>().ok().filter(|n| (1..=24).contains(n))?;
    let glyph = match n {
        1..=12 => Some(0x6F + (n - 1) as i32),
        13..=15 => Some(0x87 + (n - 13) as i32),
        // Public `HIToolbox/Menus.h` stops at F19, while AppKit emits 0x93 for F20.
        16..=20 => Some(0x8F + (n - 16) as i32),
        _ => None,
    };
    Some((char::from_u32(0xF704 + n - 1)?.to_string(), glyph))
}

fn parse_named_key(tok: &str) -> Option<(String, Option<i32>)> {
    let mut buf = [0u8; 10];
    let key = if tok.is_ascii() {
        let lower = lower_ascii(tok, &mut buf)?;
        if let Some(fkey) = parse_function_key(lower) { return Some(fkey); }
        lower
    } else {
        tok
    };
    let (ch, glyph) = match key {
        "escape" | "esc" | "⎋" => ("\u{1b}", Some(0x1B)),
        "return" | "enter" | "↩" | "⏎" => ("\r", Some(0x0B)),
        "tab" | "⇥" => ("\t", Some(0x02)),
        "backspace" | "⌫" => ("\u{08}", Some(0x17)),
        "space" | "␣" => (" ", Some(0x09)),
        "delete" | "del" | "⌦" => ("\u{f728}", Some(0x0A)),
        "insert" | "ins" => ("\u{f727}", None),
        "home" | "↖" => ("\u{f729}", Some(0x66)),
        "end" | "↘" => ("\u{f72b}", Some(0x69)),
        "pageup" | "pgup" | "⇞" => ("\u{f72c}", Some(0x62)),
        "pagedown" | "pgdn" | "⇟" => ("\u{f72d}", Some(0x6B)),
        "up" | "arrowup" | "↑" => ("\u{f700}", Some(0x68)),
        "down" | "arrowdown" | "↓" => ("\u{f701}", Some(0x6A)),
        "left" | "arrowleft" | "←" => ("\u{f702}", Some(0x64)),
        "right" | "arrowright" | "→" => ("\u{f703}", Some(0x65)),
        "plus" => ("+", None),
        _ => return None,
    };
    Some((ch.to_owned(), glyph))
}

/// Parses a single-chord shortcut into macOS `AXMenuItemCmd*` fields.
pub(crate) fn parse_mac_menu_cmd(raw: &str) -> Option<MacMenuCmd> {
    let s = raw.trim();
    if s.is_empty() || s.chars().any(char::is_whitespace) { return None; }
    let (prefix, key_part) = if let Some(before) = s.strip_suffix("++") {
        (!before.is_empty()).then_some((before, "+"))?
    } else if let Some(before) = s.strip_suffix('+') {
        let glyphs_only = !before.contains('+') && before.chars().all(|c| mac_glyph_name(c).is_some());
        (before.is_empty() || glyphs_only).then_some((before, "+"))?
    } else if let Some((before, after)) = s.rsplit_once('+') {
        (!before.is_empty() && !after.is_empty()).then_some((before, after))?
    } else {
        ("", s)
    };
    let (mut modifiers, mut has_cmd) = (0u32, false);
    if !prefix.is_empty() && !prefix.split('+').all(|tok| {
        if tok.is_empty() { return false; }
        if let Some(name) = mac_mod_name(tok) { apply_mod_name(name, &mut modifiers, &mut has_cmd); true }
        else { strip_leading_glyphs(tok, &mut modifiers, &mut has_cmd).is_empty() }
    }) { return None; }
    let key_tok = strip_leading_glyphs(key_part, &mut modifiers, &mut has_cmd);
    let (cmd_char, glyph) = if let Some(named) = parse_named_key(key_tok) {
        named
    } else {
        let mut chars = key_tok.chars();
        let ch = chars.next()?;
        if chars.next().is_some() || ch.is_control() || ch.is_whitespace() { return None; }
        (ch.to_uppercase().to_string(), None)
    };
    if !has_cmd { modifiers |= MOD_NO_COMMAND; }
    Some(MacMenuCmd { cmd_char, modifiers, glyph })
}

fn split_chord_parts(chord: &str) -> Vec<&str> {
    let (mut parts, mut rest) = (Vec::new(), chord);
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix('+') {
            parts.push("+");
            rest = after.strip_prefix('+').unwrap_or(after);
        } else if let Some(idx) = rest.find('+') {
            parts.push(&rest[..idx]);
            rest = &rest[idx + 1..];
            if rest.is_empty() { parts.push("+"); break; }
        } else { parts.push(rest); break; }
    }
    parts
}

/// Normalizes a shortcut hint for macOS `AXKeyShortcutsValue` using macOS modifier names.
pub(crate) fn normalize_mac_key_shortcuts(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() { return None; }
    let mut out = String::with_capacity(trimmed.len() + 8);
    for chord in trimmed.split_whitespace() {
        if !out.is_empty() { out.push(' '); }
        let mut first = true;
        let mut push_tok = |tok: &str| {
            if !first { out.push('+'); }
            out.push_str(tok);
            first = false;
        };
        for mut rem in split_chord_parts(chord) {
            while let Some(c) = rem.chars().next() {
                let Some(name) = mac_glyph_name(c) else { break };
                push_tok(name);
                rem = &rem[c.len_utf8()..];
            }
            if !rem.is_empty() { push_tok(mac_mod_name(rem).unwrap_or(rem)); }
        }
    }
    (!out.is_empty()).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::{MacMenuCmd, normalize_mac_key_shortcuts, parse_mac_menu_cmd};

    fn cmd(cmd_char: &str, modifiers: u32, glyph: Option<i32>) -> Option<MacMenuCmd> {
        Some(MacMenuCmd { cmd_char: cmd_char.to_owned(), modifiers, glyph })
    }

    #[test]
    fn parse_mac_menu_cmd_handles_glyphs_chords_and_special_keys() {
        for (input, ch, mods, glyph) in [
            ("⌘B", "B", 0, None), ("  ⌘b  ", "B", 0, None), ("⇧⌘Z", "Z", 1, None),
            ("⌃⌘F", "F", 4, None), ("⌥⇧⌘K", "K", 3, None), ("Ctrl+S", "S", 12, None),
            ("Cmd+Shift+P", "P", 1, None), ("Meta+Alt+x", "X", 2, None), ("Super+Ctrl+1", "1", 4, None),
            ("Ctrl++", "+", 12, None), ("Ctrl+Plus", "+", 12, None), ("⌘+", "+", 0, None),
            ("+", "+", 8, None), ("?", "?", 8, None), ("=", "=", 8, None),
            ("⌘⌫", "\u{08}", 0, Some(0x17)), ("⌘↩", "\r", 0, Some(0x0B)), ("⌘⏎", "\r", 0, Some(0x0B)),
            ("⌘⎋", "\u{1b}", 0, Some(0x1B)), ("⌘⇥", "\t", 0, Some(0x02)), ("⌘⌦", "\u{f728}", 0, Some(0x0A)),
            ("⌘↑", "\u{f700}", 0, Some(0x68)), ("⌘↓", "\u{f701}", 0, Some(0x6A)),
            ("⌘←", "\u{f702}", 0, Some(0x64)), ("⌘→", "\u{f703}", 0, Some(0x65)),
            ("⌘↖", "\u{f729}", 0, Some(0x66)), ("⌘↘", "\u{f72b}", 0, Some(0x69)),
            ("⌘⇞", "\u{f72c}", 0, Some(0x62)), ("⌘⇟", "\u{f72d}", 0, Some(0x6B)),
            ("⌘␣", " ", 0, Some(0x09)), ("Ctrl+Space", " ", 12, Some(0x09)),
            ("Shift+Tab", "\t", 9, Some(0x02)), ("Ins", "\u{f727}", 8, None),
            ("Alt+F4", "\u{f707}", 10, Some(0x72)), ("F5", "\u{f708}", 8, Some(0x73)),
            ("F13", "\u{f710}", 8, Some(0x87)), ("F16", "\u{f713}", 8, Some(0x8F)),
            ("F20", "\u{f717}", 8, Some(0x93)), ("F21", "\u{f718}", 8, None), ("F24", "\u{f71b}", 8, None),
        ] {
            assert_eq!(parse_mac_menu_cmd(input), cmd(ch, mods, glyph), "input={input:?}");
        }
    }

    #[test]
    fn parse_mac_menu_cmd_rejects_blank_multi_chord_and_invalid_inputs() {
        for bad in [
            "", "   ", "⌘", "Ctrl", "Ctrl+", "Ctrl+Shift+", "⇧⌘", "++", "Ctrl+++",
            "+S", "⌘K ⌘S", "Ctrl+S Ctrl+K", "HTTP/2", "Ctrl+Foo", "Foo+S", "F0", "F01", "F25", "⌘ ",
        ] {
            assert_eq!(parse_mac_menu_cmd(bad), None, "expected None for {bad:?}");
        }
    }

    #[test]
    fn normalize_mac_key_shortcuts_maps_modifiers_and_preserves_display_text() {
        for (input, want) in [
            ("", None), ("  \t ", None), ("⌘K ⌘S", Some("Command+K Command+S")),
            ("Ctrl+Shift+P", Some("Control+Shift+P")), ("Meta+Alt+S", Some("Command+Option+S")),
            ("Super+Opt+X", Some("Command+Option+X")), ("Ctrl++", Some("Control++")),
            ("⌘+", Some("Command++")), ("⇧⌘Z", Some("Shift+Command+Z")), ("HTTP/2", Some("HTTP/2")),
            ("⌘K\u{00a0}⌘S", Some("Command+K Command+S")),
        ] {
            assert_eq!(normalize_mac_key_shortcuts(input).as_deref(), want, "input={input:?}");
        }
    }
}
