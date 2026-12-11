use std::borrow::Cow;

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
        || prefix.chars().next_back().is_some_and(is_mod_glyph)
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
