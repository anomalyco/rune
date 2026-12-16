//! Promised-file leaf name sanitizing and case-insensitive deduplication shared by
//! [`super::PromisedFile`] and the platform drop sources and targets.

use std::borrow::Cow;
use std::path::{Component, Path};

use rune_core::fx::FxHashSet;

/// Maximum leaf filename size enforced in both UTF-8 bytes (POSIX `NAME_MAX`) and UTF-16 code
/// units (Windows `FILEDESCRIPTORW::cFileName` holds 260 units including the NUL terminator).
const MAX_FILENAME_UNITS: usize = 255;

/// Maximum extension length (in UTF-8 bytes, including the leading `.`) preserved during
/// filename truncation so pathological all-extension names still keep room for a stem.
const MAX_PRESERVED_EXT_BYTES: usize = 64;

/// Default filename substituted when a caller supplies an empty, traversal-only, or invalid name.
const FALLBACK_FILENAME: &str = "file";

/// Sanitizes a caller-provided promised filename into a single safe leaf filename across macOS,
/// Windows, and Linux.
///
/// Strips NUL, control, and Unicode bidirectional override characters; discards directory prefixes
/// separated by `/` or `\`; rejects empty, `.`, `..`, and dot-only names; replaces Windows-illegal
/// characters (`< > : " | ? *`) with `_`; trims leading whitespace and trailing dots/spaces;
/// prefixes Windows reserved device names (`CON`, `PRN`, `AUX`, `NUL`, `COM1`..`COM9`,
/// `COM¹`..`COM³`, `LPT1`..`LPT9`, `LPT¹`..`LPT³`, `CONIN$`, `CONOUT$`) with `_`; and truncates
/// cleanly within 255 UTF-8 bytes
/// and 255 UTF-16 code units while preserving a reasonable extension.
pub fn sanitize_promise_name(raw: &str) -> String {
    let cleaned: Cow<'_, str> = if raw.chars().any(|c| c.is_control() || is_bidi_control(c)) {
        Cow::Owned(
            raw.chars()
                .filter(|&c| !c.is_control() && !is_bidi_control(c))
                .collect(),
        )
    } else {
        Cow::Borrowed(raw)
    };
    let trimmed_slashes = cleaned.trim_end_matches(['/', '\\']);
    let leaf = trimmed_slashes.rsplit(['/', '\\']).next().unwrap_or("");
    let replaced: Cow<'_, str> = if leaf
        .bytes()
        .any(|b| matches!(b, b'<' | b'>' | b':' | b'"' | b'|' | b'?' | b'*'))
    {
        Cow::Owned(
            leaf.chars()
                .map(|c| match c {
                    '<' | '>' | ':' | '"' | '|' | '?' | '*' => '_',
                    other => other,
                })
                .collect(),
        )
    } else {
        Cow::Borrowed(leaf)
    };
    let trimmed = replaced
        .trim_start()
        .trim_end_matches(|c: char| c.is_whitespace() || c == '.');
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." || trimmed.chars().all(|c| c == '.') {
        return FALLBACK_FILENAME.to_owned();
    }
    let prefixed: Cow<'_, str> = if is_windows_reserved(trimmed) {
        let mut s = String::with_capacity(trimmed.len() + 1);
        s.push('_');
        s.push_str(trimmed);
        Cow::Owned(s)
    } else {
        Cow::Borrowed(trimmed)
    };
    let is_invalid = |s: &str| {
        s.is_empty()
            || s == "."
            || s == ".."
            || s.chars().all(|c| c == '.')
            || !is_single_normal_component(s)
    };
    let mut name = truncate_filename(prefixed, MAX_FILENAME_UNITS);
    let mut final_len = {
        let final_trimmed = name.trim_end_matches(|c: char| c.is_whitespace() || c == '.');
        if is_invalid(final_trimmed) {
            return FALLBACK_FILENAME.to_owned();
        }
        final_trimmed.len()
    };
    if is_windows_reserved(&name[..final_len]) {
        let mut guarded = String::with_capacity(final_len + 1);
        guarded.push('_');
        guarded.push_str(&name[..final_len]);
        name = truncate_filename(Cow::Owned(guarded), MAX_FILENAME_UNITS);
        let retrimmed = name.trim_end_matches(|c: char| c.is_whitespace() || c == '.');
        if is_invalid(retrimmed) {
            return FALLBACK_FILENAME.to_owned();
        }
        final_len = retrimmed.len();
    }
    match name {
        Cow::Owned(mut s) => {
            s.truncate(final_len);
            s
        }
        Cow::Borrowed(s) => s[..final_len].to_owned(),
    }
}

/// Returns collision-free leaf filenames (case-insensitively deduplicated with `" (2)"`, `" (3)"`,
/// etc., preserving extensions and staying within `MAX_FILENAME_UNITS`) preserving input order.
#[cfg_attr(not(any(test, target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
#[inline]
pub fn unique_sanitized_names<'a>(names: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    unique_sanitized_names_inner(&mut names.into_iter())
}

/// Non-generic body of [`unique_sanitized_names`], compiled once for every caller's iterator.
#[cfg_attr(not(any(test, target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
fn unique_sanitized_names_inner(iter: &mut dyn Iterator<Item = &str>) -> Vec<String> {
    use std::fmt::Write as _;
    #[inline]
    fn lowercase_key(s: &str) -> String {
        if s.is_ascii() {
            s.to_ascii_lowercase()
        } else {
            s.to_lowercase()
        }
    }
    let cap = iter.size_hint().0;
    let mut seen: FxHashSet<String> = FxHashSet::with_capacity_and_hasher(cap, Default::default());
    let mut out = Vec::with_capacity(cap);
    let mut suffix = String::new();
    for base in iter {
        let key = lowercase_key(base);
        if seen.insert(key) {
            out.push(base.to_owned());
            continue;
        }
        let (stem, ext) = split_stem_ext(base);
        let mut n = 2usize;
        loop {
            suffix.clear();
            write!(suffix, " ({n})").ok();
            let candidate = format_with_suffix(stem, &suffix, ext, MAX_FILENAME_UNITS);
            if seen.insert(lowercase_key(&candidate)) {
                out.push(candidate);
                break;
            }
            n = n.saturating_add(1);
        }
    }
    out
}

fn is_bidi_control(c: char) -> bool {
    matches!(
        c,
        '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
    )
}

fn is_windows_reserved(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or("").trim_end_matches(char::is_whitespace);
    let bytes = stem.as_bytes();
    if bytes.len() == 5 && matches!(bytes[3..], [0xC2, 0xB9 | 0xB2 | 0xB3]) {
        return bytes[..3].eq_ignore_ascii_case(b"COM") || bytes[..3].eq_ignore_ascii_case(b"LPT");
    }
    if bytes.len() < 3 || bytes.len() > 7 || !stem.is_ascii() {
        return false;
    }
    let mut upper = [0u8; 7];
    for (dst, &b) in upper.iter_mut().zip(bytes) {
        *dst = b.to_ascii_uppercase();
    }
    matches!(
        &upper[..bytes.len()],
        b"CON" | b"PRN" | b"AUX" | b"NUL" | b"CONIN$" | b"CONOUT$"
            | b"COM1" | b"COM2" | b"COM3" | b"COM4" | b"COM5" | b"COM6" | b"COM7" | b"COM8" | b"COM9"
            | b"LPT1" | b"LPT2" | b"LPT3" | b"LPT4" | b"LPT5" | b"LPT6" | b"LPT7" | b"LPT8" | b"LPT9"
    )
}

fn is_single_normal_component(name: &str) -> bool {
    let mut comps = Path::new(name).components();
    matches!((comps.next(), comps.next()), (Some(Component::Normal(_)), None))
}

fn split_stem_ext(name: &str) -> (&str, &str) {
    if let Some(dot) = name.rfind('.')
        && dot > 0
    {
        let ext = &name[dot..];
        if ext.len() > 1 && ext.len() <= MAX_PRESERVED_EXT_BYTES {
            return (&name[..dot], ext);
        }
    }
    (name, "")
}

/// Every char takes at most as many UTF-16 units as UTF-8 bytes (1/2/3/4 bytes -> 1/1/1/2
/// units), so the byte length bounds the UTF-16 length too: no `encode_utf16()` pass needed.
fn fits_limit(s: &str, max_units: usize) -> bool {
    s.len() <= max_units
}

fn truncate_prefix(s: &str, max_bytes: usize, max_utf16: usize) -> &str {
    let mut bytes = 0usize;
    let mut utf16 = 0usize;
    for (idx, ch) in s.char_indices() {
        let cb = ch.len_utf8();
        let cu = ch.len_utf16();
        if bytes + cb > max_bytes || utf16 + cu > max_utf16 {
            return &s[..idx];
        }
        bytes += cb;
        utf16 += cu;
    }
    s
}

fn truncate_filename(name: Cow<'_, str>, max_units: usize) -> Cow<'_, str> {
    if fits_limit(&name, max_units) {
        return name;
    }
    let (stem, ext) = split_stem_ext(&name);
    let ext_utf16 = ext.encode_utf16().count();
    if !ext.is_empty() && ext.len() < max_units && ext_utf16 < max_units {
        let prefix = truncate_prefix(stem, max_units - ext.len(), max_units - ext_utf16);
        if !prefix.is_empty() {
            let mut out = String::with_capacity(prefix.len() + ext.len());
            out.push_str(prefix);
            out.push_str(ext);
            return Cow::Owned(out);
        }
    }
    Cow::Owned(truncate_prefix(&name, max_units, max_units).to_owned())
}

fn format_with_suffix(stem: &str, suffix: &str, ext: &str, max_units: usize) -> String {
    let tail_bytes = suffix.len().saturating_add(ext.len());
    let tail_utf16 = suffix.encode_utf16().count().saturating_add(ext.encode_utf16().count());
    let avail_bytes = max_units.saturating_sub(tail_bytes);
    let avail_utf16 = max_units.saturating_sub(tail_utf16);
    let prefix = truncate_prefix(stem, avail_bytes, avail_utf16);
    let mut out = String::with_capacity(prefix.len() + suffix.len() + ext.len());
    out.push_str(prefix);
    out.push_str(suffix);
    out.push_str(ext);
    out
}
