//! Build-time derived pseudo-locales (`en-XA` accented/expanded/bracketed and `ar-XB` RTL
//! RLO/PDF-wrapped) for catching hardcoded strings, clipping, and mirroring bugs before
//! translations exist.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;

use crate::icu::{MAX_DEPTH, find_matching_brace, find_matching_branch_brace};

const RLO: char = '\u{202E}';
const PDF: char = '\u{202C}';

const EXPANSION_WORDS: [&str; 12] = [
    "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten", "eleven",
    "twelve",
];

/// When build-time pseudo-locales (`en-XA`, `ar-XB`) are emitted into the generated catalog.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PseudoMode {
    /// Emit only when `CARGO_CFG_DEBUG_ASSERTIONS` is set (debug builds), adding 0 bytes to
    /// release builds.
    #[default]
    DebugOnly,
    /// Emit unconditionally regardless of Cargo profile (for tests and staging builds).
    Always,
}

/// Configuration for derived build-time pseudo-locales (`en-XA` and `ar-XB`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pseudo {
    /// Derive `en-XA` (accented Latin, ~35% length expansion, `[...]` truncation brackets).
    pub en_xa: bool,
    /// Derive `ar-XB` (`rtl: true`, literal runs wrapped in RLO/PDF `\u{202E}...\u{202C}`).
    pub ar_xb: bool,
    /// Profile gating mode (defaults to [`PseudoMode::DebugOnly`]).
    pub mode: PseudoMode,
}

impl Default for Pseudo {
    fn default() -> Self {
        Self::new()
    }
}

impl Pseudo {
    /// Enables both `en-XA` and `ar-XB` in debug builds only (`0 B` in release).
    pub const fn new() -> Self {
        Self {
            en_xa: true,
            ar_xb: true,
            mode: PseudoMode::DebugOnly,
        }
    }

    /// Emits pseudo-locales unconditionally (ignoring `CARGO_CFG_DEBUG_ASSERTIONS`).
    pub const fn always(mut self) -> Self {
        self.mode = PseudoMode::Always;
        self
    }

    /// Emits pseudo-locales only when `CARGO_CFG_DEBUG_ASSERTIONS` is set.
    pub const fn debug_only(mut self) -> Self {
        self.mode = PseudoMode::DebugOnly;
        self
    }

    /// Enables or disables `en-XA` generation.
    pub const fn with_en_xa(mut self, enabled: bool) -> Self {
        self.en_xa = enabled;
        self
    }

    /// Enables or disables `ar-XB` generation.
    pub const fn with_ar_xb(mut self, enabled: bool) -> Self {
        self.ar_xb = enabled;
        self
    }

    pub(super) fn is_active(&self) -> bool {
        match self.mode {
            PseudoMode::Always => true,
            PseudoMode::DebugOnly => {
                let profile = std::env::var_os("PROFILE");
                let debug_assertions = std::env::var_os("CARGO_CFG_DEBUG_ASSERTIONS").is_some();
                is_debug_build(
                    profile.as_deref().and_then(std::ffi::OsStr::to_str),
                    debug_assertions,
                )
            }
        }
    }
}

/// Returns `true` when Cargo is building a debug profile (`PROFILE=debug`) or with debug
/// assertions enabled (`CARGO_CFG_DEBUG_ASSERTIONS`).
pub(crate) fn is_debug_build(profile: Option<&str>, debug_assertions: bool) -> bool {
    profile == Some("debug") || debug_assertions
}

/// Derives an `en-XA` catalog map from `source`, preserving all `{{name}}` placeholders, ICU
/// `{var, ...}` syntax, and `#` tokens while accenting, expanding (~35%), and bracketing text.
pub(super) fn derive_en_xa(source: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    source
        .iter()
        .map(|(k, v)| (k.clone(), transform_en_xa(v)))
        .collect()
}

/// Derives an `ar-XB` catalog map from `source`, wrapping literal text runs in RLO/PDF
/// (`\u{202E}...\u{202C}`) while keeping `{{name}}`, `{var, ...}`, and `#` outside RLO/PDF, and
/// ensuring every plural `base.other` key is populated from `source`.
pub(super) fn derive_ar_xb(
    source: &BTreeMap<String, String>,
    plurals: &[&str],
) -> BTreeMap<String, String> {
    let mut out: BTreeMap<String, String> = source
        .iter()
        .map(|(k, v)| (k.clone(), transform_ar_xb(v)))
        .collect();
    // Guarantee `base.other` is populated for every plural base so Arabic plural categories
    // (`zero`, `two`, `few`, `many`) resolve to `ar-XB`'s own RLO/PDF-wrapped `other` form rather
    // than falling through to LTR source fallbacks.
    for base in plurals {
        let other_key = [*base, ".other"].concat();
        if !out.contains_key(&other_key)
            && let Some(src_other) = source.get(&other_key)
        {
            out.insert(other_key, transform_ar_xb(src_other));
        }
    }
    out
}

pub(crate) fn transform_en_xa(src: &str) -> String {
    let mut inner = String::with_capacity(src.len() * 2 + 16);
    let visible = transform_segment(src, false, Mode::EnXa, 0, &mut inner);
    let mut out = String::with_capacity(inner.len() + 24);
    out.push('[');
    out.push_str(&inner);
    if visible > 0 {
        // ~35% length expansion using deterministic accented filler words so layout truncation
        // surfaces immediately without breaking ICU or `{{name}}` syntax.
        let target_extra = ((visible * 35) / 100).max(4);
        let mut added = 0usize;
        let mut word_idx = 0usize;
        while added < target_extra {
            let word = EXPANSION_WORDS[word_idx % EXPANSION_WORDS.len()];
            out.push(' ');
            for ch in word.chars() {
                out.push(accent_char(ch));
            }
            added += word.len() + 1;
            word_idx += 1;
        }
    }
    out.push(']');
    out
}

pub(crate) fn transform_ar_xb(src: &str) -> String {
    let mut out = String::with_capacity(src.len() + 16);
    transform_segment(src, false, Mode::ArXb, 0, &mut out);
    out
}

#[derive(Clone, Copy)]
enum Mode {
    EnXa,
    ArXb,
}

fn transform_segment(
    src: &str,
    in_plural: bool,
    mode: Mode,
    depth: usize,
    out: &mut String,
) -> usize {
    if depth > MAX_DEPTH {
        out.push_str(src);
        return 0;
    }
    let bytes = src.as_bytes();
    let mut i = 0usize;
    let mut visible = 0usize;
    let mut run = String::new();

    while i < bytes.len() {
        if bytes[i] == b'\'' {
            match bytes.get(i + 1).copied() {
                Some(b'\'') => {
                    flush_run(&mut run, mode, out);
                    out.push_str("''");
                    i += 2;
                    continue;
                }
                Some(b'{' | b'}') => {
                    flush_run(&mut run, mode, out);
                    let end = copy_quoted_literal(src, i, out);
                    i = end;
                    continue;
                }
                Some(b'#') if in_plural => {
                    flush_run(&mut run, mode, out);
                    let end = copy_quoted_literal(src, i, out);
                    i = end;
                    continue;
                }
                _ => {}
            }
        }
        if bytes[i] == b'{' {
            flush_run(&mut run, mode, out);
            if let Some(end) = try_copy_double_brace(src, i, out) {
                i = end;
                continue;
            }
            if let Some(end) =
                transform_icu_block(src, i, in_plural, mode, depth, out, &mut visible)
            {
                i = end;
                continue;
            }
            out.push('{');
            i += 1;
            continue;
        }
        if in_plural && bytes[i] == b'#' {
            flush_run(&mut run, mode, out);
            out.push('#');
            i += 1;
            continue;
        }
        let ch = src[i..].chars().next().unwrap_or('\0');
        run.push(ch);
        visible += 1;
        i += ch.len_utf8();
    }
    flush_run(&mut run, mode, out);
    visible
}

fn copy_quoted_literal(src: &str, start: usize, out: &mut String) -> usize {
    let bytes = src.as_bytes();
    let mut j = start + 1;
    while j < bytes.len() {
        if bytes[j] == b'\'' {
            if bytes.get(j + 1) == Some(&b'\'') {
                j += 2;
            } else {
                out.push_str(&src[start..=j]);
                return j + 1;
            }
        } else {
            j += 1;
        }
    }
    out.push_str(&src[start..]);
    bytes.len()
}

fn flush_run(run: &mut String, mode: Mode, out: &mut String) {
    if run.is_empty() {
        return;
    }
    match mode {
        Mode::EnXa => {
            for ch in run.chars() {
                out.push(accent_char(ch));
            }
        }
        Mode::ArXb => {
            out.push(RLO);
            out.push_str(run);
            out.push(PDF);
        }
    }
    run.clear();
}

fn try_copy_double_brace(src: &str, open: usize, out: &mut String) -> Option<usize> {
    if !src[open..].starts_with("{{") {
        return None;
    }
    let rel = src[open + 2..].find('}')?;
    let close = open + 2 + rel;
    if !src[close..].starts_with("}}") {
        return None;
    }
    let inner = &src[open + 2..close];
    if inner.contains('{') || inner.contains(',') || inner.trim().is_empty() {
        return None;
    }
    out.push_str(&src[open..close + 2]);
    Some(close + 2)
}

fn transform_icu_block(
    src: &str,
    open: usize,
    in_plural: bool,
    mode: Mode,
    depth: usize,
    out: &mut String,
    visible: &mut usize,
) -> Option<usize> {
    let close = find_matching_brace(src, open, in_plural)?;
    let inner = &src[open + 1..close];
    let Some((arg_part, rest)) = inner.split_once(',') else {
        // Simple `{name}` placeholder — copy verbatim outside RLO/PDF and unaccented.
        out.push_str(&src[open..=close]);
        return Some(close + 1);
    };
    let Some((kind_part, body)) = rest.split_once(',') else {
        out.push_str(&src[open..=close]);
        return Some(close + 1);
    };
    let kind_trimmed = kind_part.trim();
    let child_in_plural = match kind_trimmed {
        "plural" | "selectordinal" => true,
        "select" => in_plural,
        _ => {
            out.push_str(&src[open..=close]);
            return Some(close + 1);
        }
    };

    out.push('{');
    out.push_str(arg_part);
    out.push(',');
    out.push_str(kind_part);
    out.push(',');

    let body_bytes = body.as_bytes();
    let mut pos = 0usize;
    while pos < body_bytes.len() {
        let ws_start = pos;
        while pos < body_bytes.len() && body_bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        out.push_str(&body[ws_start..pos]);
        if pos >= body_bytes.len() {
            break;
        }
        if child_in_plural && body[pos..].starts_with("offset:") {
            let off_start = pos;
            pos += "offset:".len();
            while pos < body_bytes.len() && body_bytes[pos].is_ascii_digit() {
                pos += 1;
            }
            out.push_str(&body[off_start..pos]);
            continue;
        }
        let sel_start = pos;
        while pos < body_bytes.len()
            && !body_bytes[pos].is_ascii_whitespace()
            && body_bytes[pos] != b'{'
        {
            pos += 1;
        }
        out.push_str(&body[sel_start..pos]);
        let sp_start = pos;
        while pos < body_bytes.len() && body_bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        out.push_str(&body[sp_start..pos]);
        if body_bytes.get(pos) != Some(&b'{') {
            out.push_str(&body[pos..]);
            break;
        }
        let Some(b_close) = find_matching_branch_brace(body, pos, child_in_plural) else {
            out.push_str(&body[pos..]);
            break;
        };
        out.push('{');
        *visible += transform_segment(
            &body[pos + 1..b_close],
            child_in_plural,
            mode,
            depth + 1,
            out,
        );
        out.push('}');
        pos = b_close + 1;
    }
    out.push('}');
    Some(close + 1)
}

fn accent_char(ch: char) -> char {
    match ch {
        'a' => 'á', 'b' => 'ƀ', 'c' => 'ç', 'd' => 'ð', 'e' => 'é', 'f' => 'ƒ',
        'g' => 'ĝ', 'h' => 'ĥ', 'i' => 'î', 'j' => 'ĵ', 'k' => 'ķ', 'l' => 'ļ',
        'm' => 'ɱ', 'n' => 'ñ', 'o' => 'ö', 'p' => 'þ', 'q' => 'ǫ', 'r' => 'ř',
        's' => 'š', 't' => 'ţ', 'u' => 'û', 'v' => 'ṽ', 'w' => 'ŵ', 'x' => 'ẋ',
        'y' => 'ý', 'z' => 'ž',
        'A' => 'Å', 'B' => 'Ɓ', 'C' => 'Ç', 'D' => 'Ð', 'E' => 'É', 'F' => 'Ƒ',
        'G' => 'Ĝ', 'H' => 'Ĥ', 'I' => 'Î', 'J' => 'Ĵ', 'K' => 'Ķ', 'L' => 'Ļ',
        'M' => 'Ṁ', 'N' => 'Ñ', 'O' => 'Ö', 'P' => 'Þ', 'Q' => 'Ǫ', 'R' => 'Ř',
        'S' => 'Š', 'T' => 'Ţ', 'U' => 'Û', 'V' => 'Ṽ', 'W' => 'Ŵ', 'X' => 'Ẋ',
        'Y' => 'Ý', 'Z' => 'Ž',
        other => other,
    }
}