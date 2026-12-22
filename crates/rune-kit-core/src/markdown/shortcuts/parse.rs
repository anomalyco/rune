use crate::search::{eq_byte, read_u64_le};

/// Maximum UTF-8 byte length of a candidate shortcut span.
pub(super) const MAX_RAW_BYTES: usize = 48;
/// Maximum strokes in a multi-stroke chord sequence (for example `Ctrl+K Ctrl+C`).
pub(super) const MAX_STROKES: usize = 3;
/// Maximum keycaps in one chord: all 8 distinct [`ModKind`] modifiers plus 1 final key.
pub(super) const MAX_CHORD_CAPS: usize = 9;
/// Maximum keycaps across every stroke of a parsed shortcut (`MAX_STROKES * MAX_CHORD_CAPS`).
pub(super) const MAX_TOTAL_CAPS: usize = MAX_STROKES * MAX_CHORD_CAPS;

/// High bit of every byte lane in a `u64` word.
const SWAR_HI: u64 = 0x8080_8080_8080_8080u64;

const PRINTABLE_ASCII: &str =
    " !\"#$%&'()*+,-./0123456789:;<=>?@ABCDEFGHIJKLMNOPQRSTUVWXYZ[\\]^_`abcdefghijklmnopqrstuvwxyz{|}~";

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

/// Zero-allocation normalized keycap label (either a static literal or one UTF-8-encoded `char`).
#[derive(Clone, Copy, Debug)]
pub(super) enum CapLabel {
    Static(&'static str),
    Inline { buf: [u8; 4], len: u8 },
}

impl CapLabel {
    const EMPTY: Self = Self::Static("");

    #[inline]
    pub(super) fn from_ascii(byte: u8) -> Self {
        if (0x20..=0x7E).contains(&byte) {
            let i = usize::from(byte - 0x20);
            Self::Static(&PRINTABLE_ASCII[i..i + 1])
        } else {
            Self::from_char(byte as char)
        }
    }

    #[inline]
    fn from_char(ch: char) -> Self {
        let mut buf = [0u8; 4];
        let len = ch.encode_utf8(&mut buf).len() as u8;
        Self::Inline { buf, len }
    }

    #[inline]
    pub(super) fn as_str(&self) -> &str {
        match self {
            Self::Static(s) => s,
            Self::Inline { buf, len } => std::str::from_utf8(&buf[..usize::from(*len)]).unwrap_or(""),
        }
    }
}

struct ParsedChord {
    caps: [CapLabel; MAX_CHORD_CAPS],
    len: u8,
}

impl ParsedChord {
    #[inline]
    const fn empty() -> Self {
        Self { caps: [CapLabel::EMPTY; MAX_CHORD_CAPS], len: 0 }
    }

    #[inline]
    const fn single(cap: CapLabel) -> Self {
        let mut caps = [CapLabel::EMPTY; MAX_CHORD_CAPS];
        caps[0] = cap;
        Self { caps, len: 1 }
    }

    #[inline]
    const fn len(&self) -> usize {
        self.len as usize
    }

    #[inline]
    fn as_slice(&self) -> &[CapLabel] {
        &self.caps[..self.len()]
    }

    #[inline]
    fn push(&mut self, cap: CapLabel) -> bool {
        let i = self.len();
        if i >= MAX_CHORD_CAPS {
            return false;
        }
        self.caps[i] = cap;
        self.len += 1;
        true
    }
}

/// Inline, allocation-free representation of up to [`MAX_STROKES`] parsed chord strokes.
pub(super) struct ParsedStrokes {
    caps: [CapLabel; MAX_TOTAL_CAPS],
    ends: [u8; MAX_STROKES],
    count: u8,
}

impl ParsedStrokes {
    #[inline]
    const fn empty() -> Self {
        Self { caps: [CapLabel::EMPTY; MAX_TOTAL_CAPS], ends: [0; MAX_STROKES], count: 0 }
    }

    #[inline]
    fn single(chord: &ParsedChord) -> Self {
        let mut out = Self::empty();
        let n = chord.len();
        out.caps[..n].copy_from_slice(chord.as_slice());
        out.ends[0] = n as u8;
        out.count = 1;
        out
    }

    #[inline]
    fn single_cap(cap: CapLabel) -> Self {
        let mut out = Self::empty();
        out.caps[0] = cap;
        out.ends[0] = 1;
        out.count = 1;
        out
    }

    #[inline]
    pub(super) const fn stroke_count(&self) -> usize {
        self.count as usize
    }

    #[inline]
    pub(super) fn stroke(&self, index: usize) -> &[CapLabel] {
        let start = if index == 0 { 0 } else { usize::from(self.ends[index - 1]) };
        let end = usize::from(self.ends[index]);
        &self.caps[start..end]
    }

    #[inline]
    pub(super) fn iter(&self) -> impl Iterator<Item = &[CapLabel]> {
        (0..self.stroke_count()).map(move |i| self.stroke(i))
    }

    #[inline]
    fn push_chord(&mut self, chord: &ParsedChord) -> bool {
        let si = usize::from(self.count);
        let start = if si == 0 { 0 } else { usize::from(self.ends[si - 1]) };
        let end = start + chord.len();
        if si >= MAX_STROKES || end > MAX_TOTAL_CAPS {
            return false;
        }
        self.caps[start..end].copy_from_slice(chord.as_slice());
        self.ends[si] = end as u8;
        self.count += 1;
        true
    }
}

/// Byte-class flags returned by [`scan_raw_bytes`] when no `\n`, `\r`, or `\t` is present.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct RawScan {
    pub(super) has_non_ascii: bool,
    pub(super) has_ascii_ws: bool,
    pub(super) has_sep: bool,
}

/// `O(1)` leading-byte prefilter. Rejects ASCII bytes that cannot begin any valid shortcut while
/// letting every non-ASCII byte (`>= 0x80`) pass through so modifier glyphs and any future
/// `rune::text::is_keyboard_symbol` characters have zero false negatives.
#[inline]
pub(super) const fn may_lead_shortcut(first: u8) -> bool {
    matches!(first, b'A' | b'B' | b'C' | b'E' | b'H' | b'M' | b'O' | b'P' | b'S' | b'W') || first >= 0x80
}

/// Single-pass 8-byte SWAR scan over `bytes`. Returns `None` if `\n`, `\r`, or `\t` appears;
/// otherwise flags non-ASCII bytes, remaining ASCII `char::is_whitespace` bytes (`' '`, `0x0b`,
/// `0x0c`), and chord delimiters (`'+'`, `'-'`).
#[inline]
pub(super) fn scan_raw_bytes(bytes: &[u8]) -> Option<RawScan> {
    let mut non_ascii = 0u64;
    let mut ascii_ws = 0u64;
    let mut sep = 0u64;
    let chunks = bytes.chunks_exact(8);
    let rem = chunks.remainder();
    for chunk in chunks {
        let w = read_u64_le(chunk);
        if (eq_byte(w, b'\n') | eq_byte(w, b'\r') | eq_byte(w, b'\t')) != 0 {
            return None;
        }
        non_ascii |= w & SWAR_HI;
        ascii_ws |= eq_byte(w, b' ') | eq_byte(w, 0x0b) | eq_byte(w, 0x0c);
        sep |= eq_byte(w, b'+') | eq_byte(w, b'-');
    }
    for &b in rem {
        match b {
            b'\n' | b'\r' | b'\t' => return None,
            b' ' | 0x0b | 0x0c => ascii_ws |= 1,
            b'+' | b'-' => sep |= 1,
            _ => non_ascii |= u64::from(b & 0x80),
        }
    }
    Some(RawScan { has_non_ascii: non_ascii != 0, has_ascii_ws: ascii_ws != 0, has_sep: sep != 0 })
}

/// Returns the byte offset of the first `'+'` or `'-'` in `bytes` using 8-byte SWAR chunks.
#[inline]
pub(super) fn find_sep_byte(bytes: &[u8]) -> Option<usize> {
    let mut chunks = bytes.chunks_exact(8);
    let mut offset = 0usize;
    for chunk in chunks.by_ref() {
        let w = read_u64_le(chunk);
        let hit = eq_byte(w, b'+') | eq_byte(w, b'-');
        if hit != 0 {
            return Some(offset + (hit.trailing_zeros() as usize) / 8);
        }
        offset += 8;
    }
    chunks.remainder().iter().position(|&b| b == b'+' || b == b'-').map(|i| offset + i)
}

fn push_mod(seen: &mut u8, kind: ModKind) -> bool {
    let bit = 1u8 << (kind as u8);
    if *seen & bit != 0 {
        return false;
    }
    *seen |= bit;
    true
}

fn mod_glyph_info(ch: char) -> Option<(ModKind, &'static str)> {
    match ch {
        '⌃' => Some((ModKind::Ctrl, "⌃")),
        '⌥' => Some((ModKind::Alt, "⌥")),
        '⇧' => Some((ModKind::Shift, "⇧")),
        '⌘' => Some((ModKind::Cmd, "⌘")),
        _ => None,
    }
}

fn is_mod_glyph(ch: char) -> bool {
    mod_glyph_info(ch).is_some()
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
    if digits.is_empty() || digits.len() > 2 || digits.starts_with(['0', '+']) {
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
/// Returns `(chord, has_modifier)`.
fn parse_standalone_key(s: &str) -> Option<(ParsedChord, bool)> {
    let &first = s.as_bytes().first()?;
    if first >= 0x80 {
        if s.chars().all(is_mod_glyph) {
            let mut seen = 0u8;
            let mut chord = ParsedChord::empty();
            for ch in s.chars() {
                let (kind, glyph) = mod_glyph_info(ch)?;
                if !push_mod(&mut seen, kind) || !chord.push(CapLabel::Static(glyph)) {
                    return None;
                }
            }
            return Some((chord, true));
        }
        let mut chars = s.chars();
        if let (Some(ch), None) = (chars.next(), chars.next())
            && rune::text::is_keyboard_symbol(ch)
        {
            return Some((ParsedChord::single(CapLabel::from_char(ch)), false));
        }
        return None;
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
    Some((ParsedChord::single(CapLabel::Static(cap)), false))
}

/// Key token allowed as the final key of a modifier chord (`⌘K`, `Ctrl+C`, `⌥F12`, `⌘Space`).
fn parse_chord_key(s: &str) -> Option<CapLabel> {
    if s.is_empty() {
        return None;
    }
    let mut chars = s.chars();
    if let (Some(ch), None) = (chars.next(), chars.next()) {
        if ch.is_control() || ch.is_whitespace() || is_mod_glyph(ch) {
            return None;
        }
        if ch.is_ascii_alphanumeric() || is_chord_punct_key(ch) {
            return Some(CapLabel::from_ascii(ch.to_ascii_uppercase() as u8));
        }
        if is_key_symbol(ch) {
            return Some(CapLabel::from_char(ch));
        }
        return None;
    }
    if let Some(fk) = parse_f_key(s, true) {
        return Some(CapLabel::Static(fk));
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
    Some(CapLabel::Static(cap))
}

/// Splits `s` on `sep` (`'+'` or `'-'`) into a stack slice of at most [`MAX_CHORD_CAPS`] parts,
/// allowing the *opposite* sign as a final key (`"Ctrl+-"`, `"Ctrl-+"`) while rejecting trailing
/// `++` and `--` increment/decrement forms and chords with more than 8 modifiers.
fn split_chord_sep<'a>(s: &'a str, sep: char, out: &mut [&'a str; MAX_CHORD_CAPS]) -> Option<usize> {
    let mut len = 0usize;
    let mut rest = s;
    let other = if sep == '+' { "-" } else { "+" };
    while let Some((head, tail)) = rest.split_once(sep) {
        if head.is_empty() || tail.is_empty() || len >= MAX_CHORD_CAPS {
            return None;
        }
        out[len] = head;
        len += 1;
        if tail == other {
            if len >= MAX_CHORD_CAPS {
                return None;
            }
            out[len] = tail;
            len += 1;
            return Some(len);
        }
        rest = tail;
    }
    if rest.is_empty() || len >= MAX_CHORD_CAPS {
        return None;
    }
    out[len] = rest;
    len += 1;
    (len >= 2).then_some(len)
}

fn is_ambiguous_option_chord(mods: &[&str], last: &str) -> bool {
    mods.len() == 1
        && matches!(mods[0], "Option" | "OPTION")
        && last.len() == 1
        && last.as_bytes()[0].is_ascii_alphanumeric()
}

/// Parses one chord token (no spaces, except normalized `"Page Up"` / `"Page Down"` / `"Caps Lock"`).
/// Returns `(chord, has_modifier)`.
fn parse_single_chord(part: &str, may_have_sep: bool) -> Option<(ParsedChord, bool)> {
    if let Some(standalone) = parse_standalone_key(part) {
        return Some(standalone);
    }

    let &first_byte = part.as_bytes().first()?;
    // Peel leading Apple modifier glyphs (`⌘⇧K`, `⌥⌘K`, `⌘⏎`, `⌘+⇧+K`, `⌘-K`, `⌘+`, `⌘-`).
    if first_byte >= 0x80 && part.chars().next().is_some_and(is_mod_glyph) {
        let mut seen = 0u8;
        let mut chord = ParsedChord::empty();
        let mut rest = part;
        while let Some((kind, glyph, ch_len)) = rest
            .chars()
            .next()
            .and_then(|c| mod_glyph_info(c).map(|(k, g)| (k, g, c.len_utf8())))
        {
            if !push_mod(&mut seen, kind) || !chord.push(CapLabel::Static(glyph)) {
                return None;
            }
            rest = &rest[ch_len..];
            if let Some(sep) = rest.as_bytes().first().copied().filter(|&b| b == b'+' || b == b'-') {
                let after = &rest[1..];
                if !after.is_empty() {
                    if after.len() == 1 && after.as_bytes()[0] == sep {
                        return None;
                    }
                    rest = after;
                }
            }
        }
        if rest.is_empty() {
            return Some((chord, true));
        }
        let key = parse_chord_key(rest)?;
        return chord.push(key).then_some((chord, true));
    }

    if !may_have_sep {
        return None;
    }
    // Use the first `'+'` or `'-'` as the chord delimiter so `Ctrl-+` splits on `'-'`.
    let sep_idx = find_sep_byte(part.as_bytes())?;
    let sep = part.as_bytes()[sep_idx] as char;
    parse_mod_word(&part[..sep_idx])?;
    let mut pieces = [""; MAX_CHORD_CAPS];
    let count = split_chord_sep(part, sep, &mut pieces)?;
    let (last, mods) = pieces[..count].split_last()?;
    if is_ambiguous_option_chord(mods, last) {
        return None;
    }
    let mut seen = 0u8;
    let mut chord = ParsedChord::empty();
    for &m in mods {
        let (kind, label) = parse_mod_word(m)?;
        if !push_mod(&mut seen, kind) || !chord.push(CapLabel::Static(label)) {
            return None;
        }
    }
    chord.push(parse_chord_key(last)?).then_some((chord, true))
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

#[derive(Clone, Copy)]
enum Part<'a> {
    Borrowed(&'a str),
    Joined { start: u8, end: u8 },
}

impl<'a> Part<'a> {
    #[inline]
    fn as_str<'b>(self, join_buf: &'b [u8; MAX_RAW_BYTES]) -> &'b str
    where
        'a: 'b,
    {
        match self {
            Self::Borrowed(s) => s,
            Self::Joined { start, end } => {
                std::str::from_utf8(&join_buf[usize::from(start)..usize::from(end)]).unwrap_or("")
            }
        }
    }
}

/// Splits whitespace-separated tokens onto the stack while keeping `"Page Up"`, `"Page Down"`, and
/// `"Caps Lock"` intact (standalone or at the tail of `Ctrl+Page Up`, `Ctrl-Page Up`, `⌘Page Up`).
/// Returns `None` once more than [`MAX_CHORD_CAPS`] merged parts appear, since neither a spaced
/// single chord (at most 8 unique modifiers + 1 key) nor a 3-stroke sequence can accept them.
fn split_shortcut_parts<'a>(
    raw: &'a str,
    join_buf: &mut [u8; MAX_RAW_BYTES],
    parts: &mut [Part<'a>; MAX_CHORD_CAPS],
) -> Option<usize> {
    let mut words = raw.split_whitespace().peekable();
    let mut parts_len = 0usize;
    let mut join_len = 0usize;
    while let Some(w) = words.next() {
        if parts_len >= MAX_CHORD_CAPS {
            return None;
        }
        if let Some(&next) = words.peek() {
            let tail_page = ends_with_sep_word(w, "page");
            let tail_caps = ends_with_sep_word(w, "caps");
            if (tail_page && (next.eq_ignore_ascii_case("up") || next.eq_ignore_ascii_case("down")))
                || (tail_caps && next.eq_ignore_ascii_case("lock"))
            {
                let start = join_len;
                let mid = start + w.len();
                let end = mid + 1 + next.len();
                if end > MAX_RAW_BYTES {
                    return None;
                }
                join_buf[start..mid].copy_from_slice(w.as_bytes());
                join_buf[mid] = b' ';
                join_buf[mid + 1..end].copy_from_slice(next.as_bytes());
                join_len = end;
                parts[parts_len] = Part::Joined { start: start as u8, end: end as u8 };
                parts_len += 1;
                words.next();
                continue;
            }
        }
        parts[parts_len] = Part::Borrowed(w);
        parts_len += 1;
    }
    Some(parts_len)
}

/// Parses `raw` into inline per-stroke keycap labels with zero heap allocations when `raw` is
/// *exclusively* a keyboard shortcut.
pub(super) fn parse_shortcut_inline(raw: &str) -> Option<ParsedStrokes> {
    let bytes = raw.as_bytes();
    let &first = bytes.first()?;
    if bytes.len() > MAX_RAW_BYTES || !may_lead_shortcut(first) {
        return None;
    }
    if matches!(bytes[bytes.len() - 1], b'\t'..=b'\r' | b' ') {
        return None;
    }
    if first == b'E' {
        return (raw == "Esc").then(|| ParsedStrokes::single_cap(CapLabel::Static("ESC")));
    }
    if first == b'B' {
        return (raw == "Backspace").then(|| ParsedStrokes::single_cap(CapLabel::Static("BACKSPACE")));
    }
    let scan = scan_raw_bytes(bytes)?;
    if !scan.has_sep && matches!(first, b'A' | b'H' | b'M' | b'O' | b'S' | b'W') {
        return None;
    }
    let has_ws = if scan.has_non_ascii {
        if raw.trim() != raw {
            return None;
        }
        scan.has_ascii_ws || raw.chars().any(char::is_whitespace)
    } else {
        scan.has_ascii_ws
    };

    if !has_ws {
        if !scan.has_sep && first < 0x80 {
            return match raw {
                "PgUp" => Some(ParsedStrokes::single_cap(CapLabel::Static("PGUP"))),
                "PgDn" => Some(ParsedStrokes::single_cap(CapLabel::Static("PGDN"))),
                _ => None,
            };
        }
        return parse_single_chord(raw, scan.has_sep).map(|(chord, _)| ParsedStrokes::single(&chord));
    }

    let mut join_buf = [0u8; MAX_RAW_BYTES];
    let mut parts = [Part::Borrowed(""); MAX_CHORD_CAPS];
    let count = split_shortcut_parts(raw, &mut join_buf, &mut parts)?;
    if count == 0 {
        return None;
    }
    let parts = &parts[..count];
    if count == 1 {
        return parse_single_chord(parts[0].as_str(&join_buf), scan.has_sep)
            .map(|(chord, _)| ParsedStrokes::single(&chord));
    }

    // Spaced single chord (`⌘ K`, `⌥ ⌘ K`, `⌥ ↑`, `Ctrl Shift B`, `Cmd Shift P`).
    // Word-modifier spaced chords must lead with a modifier glyph or `Ctrl`/`Cmd` so prose labels
    // like `Option A` stay inline code.
    let first_part = parts[0].as_str(&join_buf);
    let spaced_lead_ok = first_part.chars().all(is_mod_glyph)
        || matches!(first_part, "Ctrl" | "CTRL" | "Control" | "CONTROL" | "Cmd" | "CMD" | "Command" | "COMMAND");
    if spaced_lead_ok
        && let Some((last, mods)) = parts.split_last()
        && let Some(key) = parse_chord_key(last.as_str(&join_buf))
    {
        let mut seen = 0u8;
        let mut chord = ParsedChord::empty();
        let mut all_mods = true;
        for m_part in mods {
            let m = m_part.as_str(&join_buf);
            if m.as_bytes().first().is_some_and(|&b| b >= 0x80) && m.chars().all(is_mod_glyph) {
                for ch in m.chars() {
                    if let Some((kind, glyph)) = mod_glyph_info(ch)
                        && push_mod(&mut seen, kind)
                        && chord.push(CapLabel::Static(glyph))
                    {
                        continue;
                    }
                    all_mods = false;
                    break;
                }
            } else if let Some((kind, word)) = parse_mod_word(m)
                && push_mod(&mut seen, kind)
                && chord.push(CapLabel::Static(word))
            {
                continue;
            } else {
                all_mods = false;
            }
            if !all_mods {
                break;
            }
        }
        if all_mods && chord.len() > 0 && chord.push(key) {
            return Some(ParsedStrokes::single(&chord));
        }
    }

    // Multi-stroke chord sequence (`⌘K ⌘S`, `Ctrl+K Ctrl+C`), up to 3 strokes, each requiring a modifier.
    if count <= MAX_STROKES {
        let mut out = ParsedStrokes::empty();
        for p in parts {
            let (chord, has_mod) = parse_single_chord(p.as_str(&join_buf), scan.has_sep)?;
            if !has_mod || chord.len() < 2 || !out.push_chord(&chord) {
                return None;
            }
        }
        if out.stroke_count() > 0 {
            return Some(out);
        }
    }

    None
}

/// Parses `raw` into per-stroke keycap labels when `raw` is *exclusively* a keyboard shortcut
/// (returning `None` for mixed spans like `"⌘⇧K › Composer chrome"`, identifiers, numbers, CLI
/// flags, keywords, arithmetic like `shift++`/`mod+1`, or prose labels like `"Option A"`).
pub(in crate::markdown) fn parse_shortcut_strokes(raw: &str) -> Option<Vec<Vec<String>>> {
    let parsed = parse_shortcut_inline(raw)?;
    let mut out = Vec::with_capacity(parsed.stroke_count());
    for stroke in parsed.iter() {
        let mut caps = Vec::with_capacity(stroke.len());
        for cap in stroke {
            caps.push(cap.as_str().to_owned());
        }
        out.push(caps);
    }
    Some(out)
}
