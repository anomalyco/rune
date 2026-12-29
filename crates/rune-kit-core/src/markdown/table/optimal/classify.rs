//! Zero-regex, zero-allocation semantic classification for Markdown table cells and columns,
//! plus non-mutating `no_wrap_ranges` collection for atomic inline tokens and punctuation seams.

use crate::markdown::{Inline, Style};

/// Semantic kind of a single Markdown table body cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(in crate::markdown::table) enum CellKind {
    Empty,
    Status,
    Num,
    NumList,
    Id,
    Code,
    Prose,
    Label,
}

/// Folded semantic kind of a Markdown table column.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(in crate::markdown::table) enum ColKind {
    Empty,
    Status,
    Num,
    NumList,
    Id,
    Code,
    Prose,
    Label,
    Mixed,
}

/// Folded column classification and numeric share (excluding empty and N/A-like cells).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::markdown::table) struct ColClass {
    pub(in crate::markdown::table) kind: ColKind,
    #[allow(dead_code)]
    pub(in crate::markdown::table) num_frac: f32,
}

const STATUS_WORDS: &[&str] = &[
    "yes", "no", "true", "false", "pass", "passed", "fail", "failed", "ok", "done", "open",
    "closed", "merged", "draft", "pending", "blocked", "skip", "skipped", "active", "idle",
    "high", "medium", "med", "low", "critical", "crit", "p0", "p1", "p2", "p3", "keep", "drop",
    "fixed", "wip", "todo", "n/a", "na", "none", "tbd", "ready", "green", "red", "yellow", "warn",
    "warning", "error", "good", "bad", "partial", "new", "old", "same", "unchanged", "removed",
    "added", "live", "stale", "on", "off",
];

/// Longest-first units accepted on the first operand of a strict numeric cell.
const NUM_UNITS_PRIMARY: &[&str] = &[
    "tok/s", "req/s", "ops/s", "GB/s", "MB/s", "KiB", "MiB", "GiB", "TiB", "kHz", "MHz", "GHz",
    "sec", "min", "fps", "KB", "MB", "GB", "TB", "ms", "µs", "us", "ns", "hr", "px", "pt", "Hz",
    "B", "s", "h", "d", "k", "M",
];

/// Longest-first units accepted on the second operand of a strict numeric range/ratio.
const NUM_UNITS_SECONDARY: &[&str] = NUM_UNITS_PRIMARY;

/// Longest-first units accepted in short atomic inline-code metrics (e.g. `` `432.68 MB` ``).
pub(super) const METRIC_CODE_UNITS: &[&str] = &[
    "dBTP", "dBFS", "KiB", "MiB", "GiB", "TiB", "sec", "min", "fps", "LOC", "KB", "MB", "GB",
    "TB", "ms", "µs", "us", "ns", "hr", "px", "pt", "Hz", "B", "s",
];

const PATH_EXTS: &[&str] = &[
    "rs", "ts", "tsx", "js", "mjs", "json", "toml", "md", "css", "html", "py", "go", "sh", "ps1",
    "exe", "dll", "dylib", "wasm", "sql", "yml", "yaml",
];

#[cfg(test)]
pub(super) const ID_PREFIXES: &[&str] = &[
    "ses_", "msg_", "tool_", "call_", "cred_", "ghp_", "gho_", "ghu_", "ghs_", "ghr_", "sk_",
    "xoxb_", "xoxa_", "xoxp_", "xoxr_", "xoxs_",
];

/// Returns `true` for parser-inserted inline-code padding and bidi isolate characters.
#[inline]
pub(super) fn is_pad_char(ch: char) -> bool {
    matches!(ch, '\u{202f}' | '\u{2066}' | '\u{2069}' | '\u{200b}')
}

/// Returns `true` for CJK ideographs, kana, Hangul syllables, and fullwidth forms.
#[inline]
pub(super) fn is_cjk(ch: char) -> bool {
    let u = ch as u32;
    matches!(
        u,
        0x2E80..=0x2EFF
            | 0x3000..=0x30FF
            | 0x31F0..=0x31FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xAC00..=0xD7AF
            | 0xF900..=0xFAFF
            | 0xFF01..=0xFF60
            | 0x20000..=0x2FA1F
    )
}

#[inline]
fn is_status_symbol(ch: char) -> bool {
    matches!(
        ch,
        '✓' | '✗' | '✔' | '✘' | '✅' | '❌' | '⚠' | '🟢' | '🔴' | '🟡' | '⚪' | '🚫' | '⏳' | '🔄'
    )
}

#[inline]
fn is_status_word(s: &str) -> bool {
    if matches!(s, "—" | "–" | "-") {
        return true;
    }
    if s.is_ascii() {
        return STATUS_WORDS.iter().any(|w| s.eq_ignore_ascii_case(w));
    }
    let stripped = s.trim_end_matches('\u{fe0f}');
    let mut chars = stripped.chars();
    matches!((chars.next(), chars.next()), (Some(c), None) if is_status_symbol(c))
}

fn is_status_emoji_phrase(s: &str) -> bool {
    let mut rest = s;
    let mut saw_sym = false;
    while let Some(ch) = rest.chars().next() {
        if is_status_symbol(ch) {
            saw_sym = true;
            rest = &rest[ch.len_utf8()..];
            if let Some(after_vs) = rest.strip_prefix('\u{fe0f}') {
                rest = after_vs;
            }
        } else {
            break;
        }
    }
    if !saw_sym {
        return false;
    }
    if rest.is_empty() {
        return true;
    }
    let trimmed = rest.trim_start_matches(char::is_whitespace);
    if trimmed.len() == rest.len() || trimmed.is_empty() {
        return false;
    }
    let mut count = 0usize;
    for ch in trimmed.chars() {
        if !(ch.is_ascii_alphanumeric() || ch == '_') {
            return false;
        }
        count += 1;
        if count > 12 {
            return false;
        }
    }
    true
}

#[inline]
pub(super) fn is_num_prefix(ch: char) -> bool {
    matches!(ch, '~' | '≈' | '<' | '>' | '≤' | '≥' | '±' | '+' | '-')
}

#[inline]
pub(super) fn is_currency(ch: char) -> bool {
    matches!(ch, '$' | '€' | '£' | '¥')
}

#[inline]
pub(super) fn strip_ws(s: &str) -> &str {
    s.trim_start_matches(char::is_whitespace)
}

pub(super) fn strip_unit_ci<'a>(s: &'a str, units: &[&str]) -> Option<&'a str> {
    for &u in units {
        if u == "µs" {
            if let Some(rest) = s.strip_prefix("µs").or_else(|| s.strip_prefix("µS")) {
                return Some(rest);
            }
            continue;
        }
        if s.len() >= u.len()
            && let Some(head) = s.get(..u.len())
            && head.eq_ignore_ascii_case(u)
        {
            return Some(&s[u.len()..]);
        }
    }
    None
}

fn parse_num_atom<'a>(mut s: &'a str, units: &[&str]) -> Option<&'a str> {
    if let Some(ch) = s.chars().next().filter(|&c| is_num_prefix(c)) {
        s = strip_ws(&s[ch.len_utf8()..]);
    }
    if let Some(ch) = s.chars().next().filter(|&c| is_currency(c)) {
        s = strip_ws(&s[ch.len_utf8()..]);
    }
    let bytes = s.as_bytes();
    if bytes.first().is_none_or(|b| !b.is_ascii_digit()) {
        return None;
    }
    let mut i = 1;
    while i < bytes.len() && matches!(bytes[i], b'0'..=b'9' | b',' | b'.' | b'_') {
        i += 1;
    }
    s = &s[i..];
    let after_ws = strip_ws(s);
    if let Some(ch) = after_ws.chars().next().filter(|&c| matches!(c, '%' | 'x' | 'X' | '×')) {
        s = &after_ws[ch.len_utf8()..];
    }
    let after_ws = strip_ws(s);
    if let Some(rest) = strip_unit_ci(after_ws, units) {
        // Ensure a unit isn't a prefix of a longer ASCII word (e.g. "10 sec" vs "10 seconds").
        if rest.as_bytes().first().is_none_or(|b| !b.is_ascii_alphabetic()) {
            s = rest;
        }
    }
    Some(s)
}

fn is_strict_num(t: &str) -> bool {
    let Some(mut s) = parse_num_atom(t, NUM_UNITS_PRIMARY) else {
        return false;
    };
    let after_ws = strip_ws(s);
    let sep_rest = after_ws
        .strip_prefix("->")
        .or_else(|| after_ws.strip_prefix('→'))
        .or_else(|| after_ws.strip_prefix('–'))
        .or_else(|| after_ws.strip_prefix('—'))
        .or_else(|| after_ws.strip_prefix('-'))
        .or_else(|| after_ws.strip_prefix('/'));
    if let Some(r) = sep_rest {
        let Some(after_second) = parse_num_atom(strip_ws(r), NUM_UNITS_SECONDARY) else {
            return false;
        };
        s = after_second;
    }
    let after_ws = strip_ws(s);
    if let Some(mut inner) = after_ws.strip_prefix('(') {
        if let Some(r) = inner.strip_prefix(['+', '-']) {
            inner = r;
        }
        let bytes = inner.as_bytes();
        if bytes.first().is_none_or(|b| !b.is_ascii_digit()) {
            return false;
        }
        let mut i = 1;
        while i < bytes.len() && matches!(bytes[i], b'0'..=b'9' | b'.' | b',') {
            i += 1;
        }
        inner = &inner[i..];
        if let Some(r) = inner.strip_prefix('%') {
            inner = r;
        }
        let Some(rest) = inner.strip_prefix(')') else {
            return false;
        };
        s = rest;
    }
    s.is_empty()
}

fn is_signed_int_commas(s: &str) -> bool {
    let Some((&sign, rest)) = s.as_bytes().split_first() else {
        return false;
    };
    if !matches!(sign, b'+' | b'-') || rest.first().is_none_or(|b| !b.is_ascii_digit()) {
        return false;
    }
    rest.iter().all(|b| b.is_ascii_digit() || *b == b',')
}

/// Matches compact ASCII diff-stats such as `"+1,152 / -87"` so they stay atomic `CellKind::Num`.
fn is_diff_stat(t: &str, vis_chars: usize) -> bool {
    if vis_chars > 18 {
        return false;
    }
    let Some((lhs, rhs)) = t.split_once('/') else {
        return false;
    };
    let lhs = lhs.strip_suffix(' ').unwrap_or(lhs);
    let rhs = rhs.strip_prefix(' ').unwrap_or(rhs);
    is_signed_int_commas(lhs) && is_signed_int_commas(rhs)
}

fn has_multi_sep(t: &str, vis_chars: usize) -> bool {
    if vis_chars < 12 || is_diff_stat(t, vis_chars) {
        return false;
    }
    let mut prev_ws = false;
    for (idx, ch) in t.char_indices() {
        if ch.is_whitespace() {
            prev_ws = true;
            continue;
        }
        if prev_ws {
            let tail = &t[idx..];
            if ch == '(' {
                if let Some(close) = tail[1..].find(')')
                    && close > 0
                {
                    return true;
                }
            } else {
                let after = tail
                    .strip_prefix("->")
                    .or_else(|| tail.strip_prefix("vs."))
                    .or_else(|| tail.strip_prefix("vs"))
                    .or_else(|| tail.strip_prefix('/'))
                    .or_else(|| tail.strip_prefix('+'))
                    .or_else(|| tail.strip_prefix('→'));
                if let Some(rest) = after
                    && rest.chars().next().is_some_and(char::is_whitespace)
                {
                    return true;
                }
            }
        }
        prev_ws = false;
    }
    false
}

#[inline]
fn all_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn is_semver(t: &str) -> bool {
    let s = t.strip_prefix(['v', 'V']).unwrap_or(t);
    let Some((maj, rest)) = s.split_once('.') else { return false };
    if !all_digits(maj) {
        return false;
    }
    let (core, pre) = match rest.split_once('-') {
        Some((c, p)) => {
            if p.is_empty() || !p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'.') {
                return false;
            }
            (c, true)
        }
        None => (rest, false),
    };
    let _ = pre;
    match core.split_once('.') {
        Some((min, pat)) => all_digits(min) && all_digits(pat),
        None => all_digits(core),
    }
}

fn is_id(t: &str) -> bool {
    if !t.is_ascii() || t.is_empty() {
        return false;
    }
    // `#1234`
    if let Some(rest) = t.strip_prefix('#') {
        return all_digits(rest);
    }
    // `PR #1234` / `PR#1234`
    if t.len() >= 4 && t[..2].eq_ignore_ascii_case("pr") {
        let rest = strip_ws(&t[2..]);
        if let Some(num) = rest.strip_prefix('#') {
            return all_digits(num);
        }
    }
    // Semver `v2.6.7`
    if is_semver(t) {
        return true;
    }
    // 7..=12 hex SHA
    if (7..=12).contains(&t.len()) && t.bytes().all(|b| b.is_ascii_hexdigit()) {
        return true;
    }
    // `A-123` (1..=4 ASCII letters, `-`, 1+ digits)
    if let Some((lhs, rhs)) = t.split_once('-')
        && (1..=4).contains(&lhs.len())
        && lhs.bytes().all(|b| b.is_ascii_alphabetic())
        && all_digits(rhs)
    {
        return true;
    }
    // `ses_` + 6+ ASCII alnum
    if t.len() >= 10
        && t[..4].eq_ignore_ascii_case("ses_")
        && t[4..].bytes().all(|b| b.is_ascii_alphanumeric())
    {
        return true;
    }
    // `^[A-Z]{1,3}\d{1,3}$` (e.g. `M8`, `M13`, `P0`, `W8`)
    let bytes = t.as_bytes();
    let alpha_end = bytes.iter().position(|b| !b.is_ascii_uppercase()).unwrap_or(bytes.len());
    if (1..=3).contains(&alpha_end) {
        let tail = &t[alpha_end..];
        if (1..=3).contains(&tail.len()) && all_digits(tail) {
            return true;
        }
    }
    // Case-insensitive `P[0-3] | Q[1-4] | [WTSR]\d+`
    let first = bytes[0].to_ascii_uppercase();
    let tail = &t[1..];
    match first {
        b'P' => matches!(tail, "0" | "1" | "2" | "3"),
        b'Q' => matches!(tail, "1" | "2" | "3" | "4"),
        b'W' | b'T' | b'S' | b'R' => all_digits(tail),
        _ => false,
    }
}

fn starts_with_num_lead(mut t: &str) -> bool {
    if let Some(ch) = t.chars().next().filter(|&c| is_num_prefix(c)) {
        t = &t[ch.len_utf8()..];
    }
    if let Some(ch) = t.chars().next().filter(|&c| is_currency(c)) {
        t = &t[ch.len_utf8()..];
    }
    t.as_bytes().first().is_some_and(u8::is_ascii_digit)
}

fn has_path_like(t: &str) -> bool {
    if t.contains("http://") || t.contains("https://") || t.contains("::") {
        return true;
    }
    let b = t.as_bytes();
    if b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\' {
        return true;
    }
    // `foo/bar/`
    let is_seg = |c: u8| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'-');
    let mut slashes = 0usize;
    let mut seg_len = 0usize;
    for &c in b {
        if c == b'/' {
            if seg_len > 0 {
                slashes += 1;
                if slashes >= 2 {
                    return true;
                }
            } else {
                slashes = 0;
            }
            seg_len = 0;
        } else if is_seg(c) {
            seg_len += 1;
        } else {
            slashes = 0;
            seg_len = 0;
        }
    }
    // Known file extension at a word boundary
    for (i, &c) in b.iter().enumerate() {
        if c == b'.' && i + 1 < b.len() {
            let start = i + 1;
            let mut end = start;
            while end < b.len() && (b[end].is_ascii_alphanumeric() || b[end] == b'_') {
                end += 1;
            }
            let ext = &t[start..end];
            if PATH_EXTS.contains(&ext) {
                return true;
            }
        }
    }
    // `_[a-z0-9]+_[a-z0-9]+`
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'_' {
            let mut j = i + 1;
            while j < b.len() && (b[j].is_ascii_lowercase() || b[j].is_ascii_digit()) {
                j += 1;
            }
            if j > i + 1 && j < b.len() && b[j] == b'_' {
                let k = j + 1;
                if k < b.len() && (b[k].is_ascii_lowercase() || b[k].is_ascii_digit()) {
                    return true;
                }
            }
        }
        i += 1;
    }
    false
}

/// Returns `true` when `inl` is solely a single inline code span (ignoring `CodePad` and outer whitespace).
pub(super) fn is_single_code_inline(inl: &Inline) -> bool {
    let mut code_range: Option<(usize, usize)> = None;
    for &(a, b, st) in &inl.spans {
        if st == Style::Code {
            if code_range.is_some() {
                return false;
            }
            code_range = Some((a as usize, b as usize));
        }
    }
    let Some((ca, cb)) = code_range else { return false };
    let before = inl.text.get(..ca).unwrap_or("");
    let after = inl.text.get(cb..).unwrap_or("");
    before.chars().all(|c| c.is_whitespace() || is_pad_char(c))
        && after.chars().all(|c| c.is_whitespace() || is_pad_char(c))
}

/// Returns `true` when `inl` contains at least one [`Style::Code`] span.
#[inline]
pub(super) fn has_code_span(inl: &Inline) -> bool {
    inl.spans.iter().any(|s| s.2 == Style::Code)
}

/// Returns `true` for N/A-like placeholder cells excluded from the numeric share denominator.
pub(super) fn is_na_cell(inl: &Inline) -> bool {
    let mut buf = [0u8; 32];
    let Some(t) = plain_into_buf(inl, &mut buf) else { return false };
    ["n/a", "na", "never", "none", "not run", "skipped", "tbd"]
        .iter()
        .any(|w| t.eq_ignore_ascii_case(w))
        || matches!(t, "—" | "–" | "-" | "...")
}

/// Copies `inl`'s trimmed, unpadded visible text (newlines mapped to `' '`) into `buf` without
/// allocating. Returns `None` if it exceeds `buf.len()`.
fn plain_into_buf<'a>(inl: &'a Inline, buf: &'a mut [u8]) -> Option<&'a str> {
    let has_pad = inl.spans.iter().any(|s| s.2 == Style::CodePad);
    if !has_pad && !inl.text.contains('\n') {
        let t = inl.text.trim_matches(|c: char| c.is_whitespace() || is_pad_char(c));
        return (t.len() <= buf.len()).then_some(t);
    }
    let mut len = 0usize;
    let mut started = false;
    let mut last_non_ws = 0usize;
    for ch in inl.text.chars() {
        if is_pad_char(ch) {
            continue;
        }
        let ch = if ch == '\n' { ' ' } else { ch };
        if !started {
            if ch.is_whitespace() {
                continue;
            }
            started = true;
        }
        let n = ch.len_utf8();
        if len + n > buf.len() {
            return None;
        }
        ch.encode_utf8(&mut buf[len..len + n]);
        len += n;
        if !ch.is_whitespace() {
            last_non_ws = len;
        }
    }
    std::str::from_utf8(&buf[..last_non_ws]).ok()
}

/// Classifies a single table body cell without regexes or heap allocation.
pub(in crate::markdown::table) fn classify_cell(inl: &Inline) -> CellKind {
    if inl.text.is_empty() {
        return CellKind::Empty;
    }
    let mut code_spans = 0usize;
    let mut code_chars = 0usize;
    let mut single_code: Option<&str> = None;
    for &(a, b, st) in &inl.spans {
        if st == Style::Code {
            code_spans += 1;
            if let Some(s) = inl.text.get(a as usize..b as usize) {
                code_chars += s.chars().count();
                if code_spans == 1 {
                    single_code = Some(s);
                } else {
                    single_code = None;
                }
            }
        }
    }

    let mut buf = [0u8; 256];
    let Some(t) = plain_into_buf(inl, &mut buf) else {
        // Longer than 256 UTF-8 bytes: only a single code span or single-word bare path is `Code`.
        if let Some(cs) = single_code
            && is_single_code_inline(inl)
            && cs.split_whitespace().count() <= 3
        {
            return CellKind::Code;
        }
        let trimmed = inl.text.trim_matches(|c: char| c.is_whitespace() || is_pad_char(c));
        if !trimmed.chars().any(char::is_whitespace) && has_path_like(trimmed) {
            return CellKind::Code;
        }
        return CellKind::Prose;
    };

    if t.is_empty() || matches!(t, "—" | "–" | "-" | "...") {
        return CellKind::Empty;
    }
    if is_status_word(t) || is_status_emoji_phrase(t) {
        return CellKind::Status;
    }

    let mut vis_chars = 0usize;
    let mut vis_width = 0usize;
    let mut cjk_chars = 0usize;
    let mut digits = 0usize;
    let mut letters = 0usize;
    let mut words = 0usize;
    let mut in_word = false;
    let mut non_cjk_words = 0usize;
    let mut in_non_cjk = false;
    for ch in t.chars() {
        vis_chars += 1;
        let cjk = is_cjk(ch);
        if cjk {
            cjk_chars += 1;
            vis_width += 2;
        } else {
            vis_width += 1;
        }
        if ch.is_ascii_digit() {
            digits += 1;
        } else if ch.is_ascii_alphabetic() {
            letters += 1;
        }
        if ch.is_whitespace() {
            in_word = false;
            in_non_cjk = false;
        } else {
            if !in_word {
                words += 1;
                in_word = true;
            }
            if cjk {
                in_non_cjk = false;
            } else if ch.is_alphanumeric() && !in_non_cjk {
                non_cjk_words += 1;
                in_non_cjk = true;
            }
        }
    }

    let multi_sep = has_multi_sep(t, vis_chars);
    let strict_num = is_strict_num(t);
    if !multi_sep && strict_num {
        return CellKind::Num;
    }
    if is_id(t) {
        return CellKind::Id;
    }
    if multi_sep && strict_num {
        return CellKind::NumList;
    }
    if words <= 7
        && vis_width <= 42
        && starts_with_num_lead(t)
        && digits >= 2
        && (digits as f32) >= (letters as f32) * 0.65
    {
        return if multi_sep || t.contains('(') { CellKind::NumList } else { CellKind::Num };
    }

    let is_single_code =
        code_spans == 1 && (code_chars as f32) >= (vis_chars as f32) * 0.72 && words <= 3;
    let is_bare_path = words == 1 && vis_chars >= 10 && has_path_like(t);
    if is_single_code || is_bare_path {
        if words == 1
            && (2..=10).contains(&t.len())
            && t.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
        {
            return CellKind::Status;
        }
        return CellKind::Code;
    }

    let eff_words = non_cjk_words as f32 + cjk_chars as f32 * 0.5;
    if eff_words >= 6.0 || vis_width >= 42 {
        return CellKind::Prose;
    }
    if words <= 2
        && vis_width <= 16
        && let Some(first) = t.split_whitespace().next()
        && is_status_word(first)
    {
        return CellKind::Status;
    }
    CellKind::Label
}

/// Folds per-cell classifications for one column into a [`ColClass`].
pub(in crate::markdown::table) fn classify_column(kinds: &[CellKind], na_count: usize) -> ColClass {
    let mut counts = [0usize; 8];
    let mut non_empty = 0usize;
    for &k in kinds {
        if k == CellKind::Empty {
            continue;
        }
        non_empty += 1;
        counts[k as usize] += 1;
    }
    if non_empty == 0 {
        return ColClass { kind: ColKind::Empty, num_frac: 0.0 };
    }
    let num = counts[CellKind::Num as usize];
    let num_list = counts[CellKind::NumList as usize];
    let status = counts[CellKind::Status as usize];
    let id = counts[CellKind::Id as usize];
    let code = counts[CellKind::Code as usize];
    let prose = counts[CellKind::Prose as usize];
    let label = counts[CellKind::Label as usize];

    let num_total = num + num_list;
    let num_denom = non_empty.saturating_sub(na_count).max(1) as f32;
    let num_frac = num_total as f32 / num_denom;
    let ne = non_empty as f32;

    let order = [
        (ColKind::Num, num),
        (ColKind::NumList, num_list),
        (ColKind::Status, status),
        (ColKind::Id, id),
        (ColKind::Code, code),
        (ColKind::Prose, prose),
        (ColKind::Label, label),
    ];
    let (top_kind, top_cnt) = order.into_iter().max_by_key(|&(_, c)| c).unwrap_or((ColKind::Mixed, 0));

    let kind = if num_frac >= 0.55 {
        if num_list >= num { ColKind::NumList } else { ColKind::Num }
    } else if top_cnt as f32 / ne >= 0.55 {
        top_kind
    } else if prose as f32 / ne >= 0.3 {
        ColKind::Prose
    } else if num_frac >= 0.45 {
        ColKind::NumList
    } else if code as f32 / ne >= 0.4 {
        ColKind::Code
    } else if (status + id) as f32 / ne >= 0.6 {
        ColKind::Status
    } else {
        ColKind::Mixed
    };
    ColClass { kind, num_frac }
}

pub(in crate::markdown::table) use super::nowrap::{
    collect_no_wrap_ranges, is_short_ident_code, is_short_metric_code,
};
#[cfg(test)]
pub(in crate::markdown::table) use super::nowrap::is_long_filename_code;
