//! CSS `font-family` formatting and sanitization for exported text elements and spans.

use std::borrow::Cow;

use crate::runtime::web_a11y::sanitize_font_family;

/// Formats a [`crate::tok::Family`] as a safe CSS `font-family` declaration value.
///
/// Matches `Family::Named`'s contract: a value without a comma is one literal family name, while a
/// value containing a comma is a CSS family list whose entries are tried in order before
/// `var(--rune-sans)`. Unquoted CSS generic keywords stay unquoted; named families (including
/// explicitly quoted generic names such as `"ui-monospace"`) are sanitized and double-quoted.
pub(super) fn family(f: crate::tok::Family) -> Cow<'static, str> {
    match f {
        crate::tok::Family::Sans => Cow::Borrowed("var(--rune-sans)"),
        crate::tok::Family::Mono | crate::tok::Family::SystemMono => {
            Cow::Borrowed("var(--rune-mono)")
        }
        crate::tok::Family::Named(name) => format_named_family(name),
    }
}

/// Sanitizes an inline `SpanFamily::Named` list for an HTML `style` attribute.
pub(super) fn sanitize_span_family(list: &str) -> String {
    let base = sanitize_font_family(list);
    let mut out = String::with_capacity(base.len());
    for ch in base.chars() {
        if !matches!(ch, '(' | ')' | ':' | '/') {
            out.push(ch);
        }
    }
    let trimmed = out.trim();
    if trimmed.len() == out.len() {
        out
    } else {
        trimmed.to_owned()
    }
}

fn format_named_family(name: &str) -> Cow<'static, str> {
    if !name.contains(',') {
        let clean = sanitize_font_family(name);
        if clean.is_empty() {
            return Cow::Borrowed("var(--rune-sans)");
        }
        let mut out = String::with_capacity(clean.len() + 2);
        push_quoted_family(&mut out, &clean);
        return Cow::Owned(out);
    }

    let mut out = String::with_capacity(name.len() + 24);
    for_each_family_entry(name, |raw, quoted| {
        if !quoted && let Some(keyword) = css_generic_keyword(raw.trim()) {
            if !out.is_empty() {
                out.push(',');
            }
            out.push_str(keyword);
            return;
        }
        let clean = sanitize_font_family(raw);
        if clean.is_empty() {
            return;
        }
        if !out.is_empty() {
            out.push(',');
        }
        push_quoted_family(&mut out, &clean);
    });
    if out.is_empty() {
        Cow::Borrowed("var(--rune-sans)")
    } else {
        out.push_str(",var(--rune-sans)");
        Cow::Owned(out)
    }
}

fn push_quoted_family(out: &mut String, clean: &str) {
    out.push('"');
    for ch in clean.chars() {
        if matches!(ch, '\\' | '"') {
            out.push('\\');
        }
        out.push(ch);
    }
    out.push('"');
}

/// Splits a comma-separated CSS `font-family` list, preserving commas inside properly matched
/// single- or double-quoted entries and reporting whether each entry was quoted.
fn for_each_family_entry(list: &str, mut visit: impl FnMut(&str, bool)) {
    let bytes = list.as_bytes();
    let mut pos = 0;
    while pos < bytes.len() {
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos >= bytes.len() {
            break;
        }
        let first = bytes[pos];
        if (first == b'"' || first == b'\'')
            && let Some(close) = find_closing_quote(bytes, pos, first)
        {
            let mut after = close + 1;
            while after < bytes.len() && bytes[after].is_ascii_whitespace() {
                after += 1;
            }
            if after == bytes.len() || bytes[after] == b',' {
                visit(&list[pos + 1..close], true);
                pos = if after < bytes.len() { after + 1 } else { bytes.len() };
                continue;
            }
        }
        let end = list[pos..].find(',').map_or(bytes.len(), |off| pos + off);
        visit(&list[pos..end], false);
        pos = if end < bytes.len() { end + 1 } else { bytes.len() };
    }
}

fn find_closing_quote(bytes: &[u8], open: usize, quote: u8) -> Option<usize> {
    let mut i = open + 1;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' {
            i = i.checked_add(2)?;
            continue;
        }
        if b == quote {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// Returns the canonical CSS generic (or platform system) font-family keyword for `name`, matched
/// ASCII case-insensitively.
fn css_generic_keyword(name: &str) -> Option<&'static str> {
    let b = name.as_bytes();
    if b.len() < 4 || b.len() > 18 {
        return None;
    }
    let mut lower = [0u8; 18];
    for (dst, &src) in lower.iter_mut().zip(b) {
        *dst = src.to_ascii_lowercase();
    }
    match &lower[..b.len()] {
        b"serif" => Some("serif"),
        b"sans-serif" => Some("sans-serif"),
        b"monospace" => Some("monospace"),
        b"cursive" => Some("cursive"),
        b"fantasy" => Some("fantasy"),
        b"system-ui" => Some("system-ui"),
        b"ui-serif" => Some("ui-serif"),
        b"ui-sans-serif" => Some("ui-sans-serif"),
        b"ui-monospace" => Some("ui-monospace"),
        b"ui-rounded" => Some("ui-rounded"),
        b"emoji" => Some("emoji"),
        b"math" => Some("math"),
        b"fangsong" => Some("fangsong"),
        b"-apple-system" => Some("-apple-system"),
        b"blinkmacsystemfont" => Some("BlinkMacSystemFont"),
        _ => None,
    }
}
