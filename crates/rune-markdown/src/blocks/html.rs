//! CommonMark §4.6 HTML block start/end matchers and reusable HTML tag scanners.

use crate::util::is_ascii_ws;

/// Matches the start of a CommonMark §4.6 HTML block (types 1–7) at the first
/// non-space byte of a line (`0..=3` leading spaces already stripped).
pub(crate) fn match_start(line: &str, allow_type7: bool) -> Option<u8> {
    let bytes = line.as_bytes();
    if bytes.len() < 2 || bytes[0] != b'<' {
        return None;
    }
    if bytes.starts_with(b"<!--") {
        return Some(2);
    }
    if bytes.starts_with(b"<?") {
        return Some(3);
    }
    if bytes.starts_with(b"<![CDATA[") {
        return Some(5);
    }
    if bytes.len() >= 3 && bytes[1] == b'!' && bytes[2].is_ascii_alphabetic() {
        return Some(4);
    }
    let closing = bytes[1] == b'/';
    let name_start = if closing { 2 } else { 1 };
    let name_end = scan_tag_name(bytes, name_start)?;
    let name = &line[name_start..name_end];
    if !closing && is_type1_tag(name) && is_type1_boundary(bytes.get(name_end).copied()) {
        return Some(1);
    }
    if is_type6_tag(name) && is_type6_boundary(bytes, name_end) {
        return Some(6);
    }
    if allow_type7 && (closing || !is_type1_tag(name)) {
        let len = if closing {
            scan_close_tag(bytes)
        } else {
            scan_open_tag(bytes)
        }?;
        if bytes[len..].iter().all(|&b| b == b' ' || b == b'\t') {
            return Some(7);
        }
    }
    None
}

/// Returns `true` if `line` terminates a CommonMark §4.6 HTML block of `kind` (1–5).
/// Types 6 and 7 terminate on a blank line (handled by the caller).
pub(crate) fn matches_end(kind: u8, line: &str) -> bool {
    let bytes = line.as_bytes();
    match kind {
        1 => contains_type1_close(bytes),
        2 => find_bytes(bytes, b"-->").is_some(),
        3 => find_bytes(bytes, b"?>").is_some(),
        4 => bytes.contains(&b'>'),
        5 => find_bytes(bytes, b"]]>").is_some(),
        _ => false,
    }
}

/// Outcome of scanning an inline HTML tag when tracking monotonic EOF watermarks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TagScan {
    Matched(usize),
    NoMatch,
    EofAngle { saw_gt_in_quote: bool },
    EofSingleQuote,
    EofDoubleQuote,
}

/// Scans a CommonMark §6.6 HTML open tag starting at `bytes[0] == b'<'`, returning a
/// [`TagScan`] distinguishing syntax mismatch from reaching EOF while expecting a closer.
pub(crate) fn scan_open_tag_cached(
    bytes: &[u8],
    no_single_quote: bool,
    no_double_quote: bool,
) -> TagScan {
    if bytes.first() != Some(&b'<') {
        return TagScan::NoMatch;
    }
    let Some(mut i) = scan_tag_name(bytes, 1) else {
        return TagScan::NoMatch;
    };
    let mut saw_gt_in_quote = false;
    loop {
        let ws_start = i;
        while i < bytes.len() && is_html_ws(bytes[i]) {
            i += 1;
        }
        let had_ws = i > ws_start;
        if i >= bytes.len() {
            return TagScan::EofAngle { saw_gt_in_quote };
        }
        if bytes[i] == b'>' {
            return TagScan::Matched(i + 1);
        }
        if bytes[i] == b'/' {
            return if bytes.get(i + 1) == Some(&b'>') {
                TagScan::Matched(i + 2)
            } else {
                TagScan::NoMatch
            };
        }
        if !had_ws || !is_attr_name_start(bytes[i]) {
            return TagScan::NoMatch;
        }
        i += 1;
        while i < bytes.len() && is_attr_name_cont(bytes[i]) {
            i += 1;
        }
        let before_eq = i;
        while i < bytes.len() && is_html_ws(bytes[i]) {
            i += 1;
        }
        if bytes.get(i) != Some(&b'=') {
            i = before_eq;
            continue;
        }
        i += 1;
        while i < bytes.len() && is_html_ws(bytes[i]) {
            i += 1;
        }
        let Some(&quote) = bytes.get(i) else {
            return TagScan::EofAngle { saw_gt_in_quote };
        };
        if quote == b'\'' || quote == b'"' {
            if (quote == b'\'' && no_single_quote) || (quote == b'"' && no_double_quote) {
                return TagScan::NoMatch;
            }
            i += 1;
            let Some(rel) = bytes[i..].iter().position(|&b| b == quote) else {
                return if quote == b'\'' {
                    TagScan::EofSingleQuote
                } else {
                    TagScan::EofDoubleQuote
                };
            };
            if !saw_gt_in_quote && bytes[i..i + rel].contains(&b'>') {
                saw_gt_in_quote = true;
            }
            i += rel + 1;
        } else {
            let val_start = i;
            while i < bytes.len() && is_unquoted_attr_byte(bytes[i]) {
                i += 1;
            }
            if i == val_start {
                return TagScan::NoMatch;
            }
        }
    }
}

fn scan_open_tag(bytes: &[u8]) -> Option<usize> {
    match scan_open_tag_cached(bytes, false, false) {
        TagScan::Matched(len) => Some(len),
        _ => None,
    }
}
/// Scans a CommonMark §6.6 HTML closing tag starting at `bytes[0..2] == b"</"`, returning
/// its total byte length including the closing `'>'`.
pub(crate) fn scan_close_tag(bytes: &[u8]) -> Option<usize> {
    if bytes.len() < 4 || bytes[0] != b'<' || bytes[1] != b'/' {
        return None;
    }
    let mut i = scan_tag_name(bytes, 2)?;
    while i < bytes.len() && is_html_ws(bytes[i]) {
        i += 1;
    }
    (bytes.get(i) == Some(&b'>')).then_some(i + 1)
}

#[inline]
fn scan_tag_name(bytes: &[u8], start: usize) -> Option<usize> {
    if !bytes.get(start)?.is_ascii_alphabetic() {
        return None;
    }
    let mut i = start + 1;
    while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'-') {
        i += 1;
    }
    Some(i)
}

#[inline]
fn is_html_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r')
}

#[inline]
fn is_attr_name_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || b == b':'
}

#[inline]
fn is_attr_name_cont(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':' | b'-')
}

#[inline]
fn is_unquoted_attr_byte(b: u8) -> bool {
    !is_ascii_ws(b) && !matches!(b, b'"' | b'\'' | b'=' | b'<' | b'>' | b'`')
}

#[inline]
fn is_type1_tag(name: &str) -> bool {
    name.eq_ignore_ascii_case("pre")
        || name.eq_ignore_ascii_case("script")
        || name.eq_ignore_ascii_case("style")
        || name.eq_ignore_ascii_case("textarea")
}

#[inline]
fn is_type1_boundary(next: Option<u8>) -> bool {
    match next {
        None => true,
        Some(b) => b == b' ' || b == b'\t' || b == b'>',
    }
}

#[inline]
fn is_type6_boundary(bytes: &[u8], idx: usize) -> bool {
    match bytes.get(idx).copied() {
        None => true,
        Some(b' ' | b'\t' | b'>') => true,
        Some(b'/') => bytes.get(idx + 1) == Some(&b'>'),
        _ => false,
    }
}

fn is_type6_tag(name: &str) -> bool {
    if name.len() > 10 || !name.is_ascii() {
        return false;
    }
    let mut lower = [0u8; 10];
    for (dst, &src) in lower.iter_mut().zip(name.as_bytes()) {
        *dst = src.to_ascii_lowercase();
    }
    let key = core::str::from_utf8(&lower[..name.len()]).unwrap_or("");
    TYPE6_TAGS.binary_search(&key).is_ok()
}

fn contains_type1_close(bytes: &[u8]) -> bool {
    let mut i = 0usize;
    while i + 5 <= bytes.len() {
        if bytes[i] == b'<' && bytes[i + 1] == b'/' {
            let rest = &bytes[i + 2..];
            if starts_ci(rest, b"pre>")
                || starts_ci(rest, b"style>")
                || starts_ci(rest, b"script>")
                || starts_ci(rest, b"textarea>")
            {
                return true;
            }
        }
        i += 1;
    }
    false
}

#[inline]
fn starts_ci(haystack: &[u8], lower_needle: &[u8]) -> bool {
    haystack.len() >= lower_needle.len()
        && haystack[..lower_needle.len()]
            .iter()
            .zip(lower_needle)
            .all(|(a, b)| a.to_ascii_lowercase() == *b)
}

#[inline]
pub(crate) fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

const TYPE6_TAGS: &[&str] = &[
    "address",
    "article",
    "aside",
    "base",
    "basefont",
    "blockquote",
    "body",
    "caption",
    "center",
    "col",
    "colgroup",
    "dd",
    "details",
    "dialog",
    "dir",
    "div",
    "dl",
    "dt",
    "fieldset",
    "figcaption",
    "figure",
    "footer",
    "form",
    "frame",
    "frameset",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "head",
    "header",
    "hr",
    "html",
    "iframe",
    "legend",
    "li",
    "link",
    "main",
    "menu",
    "menuitem",
    "nav",
    "noframes",
    "ol",
    "optgroup",
    "option",
    "p",
    "param",
    "search",
    "section",
    "summary",
    "table",
    "tbody",
    "td",
    "tfoot",
    "th",
    "thead",
    "title",
    "tr",
    "track",
    "ul",
];
