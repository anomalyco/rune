//! CommonMark §4.6 HTML block start/end matchers and reusable HTML tag scanners.

use core::cmp::Ordering;

use crate::util::{eq_byte, is_ascii_ws};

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
        4 => find_byte(bytes, b'>').is_some(),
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
            let Some((rel, found_gt)) = find_quote_close(&bytes[i..], quote, saw_gt_in_quote)
            else {
                return if quote == b'\'' {
                    TagScan::EofSingleQuote
                } else {
                    TagScan::EofDoubleQuote
                };
            };
            saw_gt_in_quote = found_gt;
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
    let bytes = name.as_bytes();
    let len = bytes.len();
    if len == 0 || len > MAX_TYPE6_LEN {
        return false;
    }
    let count = usize::from(TYPE6_BUCKET_LEN[len]);
    if count == 0 {
        return false;
    }
    // Every pool byte is ASCII lowercase, so non-ASCII bytes passed through unchanged never match.
    let mut lower = [0u8; MAX_TYPE6_LEN];
    for (dst, &src) in lower.iter_mut().zip(bytes) {
        *dst = src.to_ascii_lowercase();
    }
    let key = &lower[..len];
    let base = usize::from(TYPE6_BUCKET_OFF[len]);
    // Buckets preserve `TYPE6_TAGS` sorted order; `count <= u8::MAX` so `lo + hi` cannot overflow.
    let mut lo = 0usize;
    let mut hi = count;
    while lo < hi {
        let mid = (lo + hi) >> 1;
        let start = base + mid * len;
        match TYPE6_POOL[start..start + len].cmp(key) {
            Ordering::Less => lo = mid + 1,
            Ordering::Greater => hi = mid,
            Ordering::Equal => return true,
        }
    }
    false
}

fn contains_type1_close(bytes: &[u8]) -> bool {
    let limit = bytes.len().saturating_sub(4);
    let mut pos = 0usize;
    while let Some(rel) = find_byte(&bytes[pos..limit], b'<') {
        let i = pos + rel;
        if bytes[i + 1] == b'/' {
            let rest = &bytes[i + 2..];
            if starts_ci(rest, b"pre>")
                || starts_ci(rest, b"style>")
                || starts_ci(rest, b"script>")
                || starts_ci(rest, b"textarea>")
            {
                return true;
            }
        }
        pos = i + 1;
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

/// Returns the offset of the first `needle` byte in `bytes`, using 8-byte SWAR chunks.
#[inline]
pub(super) fn find_byte(bytes: &[u8], needle: u8) -> Option<usize> {
    let (chunks, tail) = bytes.as_chunks::<8>();
    for (idx, chunk) in chunks.iter().enumerate() {
        let mask = eq_byte(u64::from_le_bytes(*chunk), needle);
        if mask != 0 {
            return Some(idx * 8 + (mask.trailing_zeros() >> 3) as usize);
        }
    }
    let base = chunks.len() * 8;
    for (idx, &b) in tail.iter().enumerate() {
        if b == needle {
            return Some(base + idx);
        }
    }
    None
}

/// Finds the first `quote` byte in `bytes` while reporting whether `'>'` preceded it.
///
/// Inspects `quote` and `'>'` in a single 8-byte SWAR pass when `saw_gt` is `false`, stopping at
/// the earliest matching byte so a `'>'` after `quote` never sets the flag.
#[inline]
fn find_quote_close(bytes: &[u8], quote: u8, saw_gt: bool) -> Option<(usize, bool)> {
    if saw_gt {
        return find_byte(bytes, quote).map(|rel| (rel, true));
    }
    let (chunks, tail) = bytes.as_chunks::<8>();
    for (idx, chunk) in chunks.iter().enumerate() {
        let w = u64::from_le_bytes(*chunk);
        let mask = eq_byte(w, quote) | eq_byte(w, b'>');
        if mask != 0 {
            let lane = (mask.trailing_zeros() >> 3) as usize;
            let pos = idx * 8 + lane;
            if chunk[lane] == quote {
                return Some((pos, false));
            }
            return find_byte(&bytes[pos + 1..], quote).map(|rel| (pos + 1 + rel, true));
        }
    }
    let base = chunks.len() * 8;
    for (lane, &b) in tail.iter().enumerate() {
        let pos = base + lane;
        if b == quote {
            return Some((pos, false));
        }
        if b == b'>' {
            return find_byte(&bytes[pos + 1..], quote).map(|rel| (pos + 1 + rel, true));
        }
    }
    None
}

#[inline]
pub(crate) fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    let nlen = needle.len();
    if nlen == 0 || nlen > haystack.len() {
        return None;
    }
    let first = needle[0];
    if nlen == 1 {
        return find_byte(haystack, first);
    }
    let limit = haystack.len() - nlen + 1;
    let rest = &needle[1..];
    let (chunks, tail) = haystack[..limit].as_chunks::<8>();
    for (idx, chunk) in chunks.iter().enumerate() {
        let mut mask = eq_byte(u64::from_le_bytes(*chunk), first);
        let base = idx * 8;
        while mask != 0 {
            let start = base + (mask.trailing_zeros() >> 3) as usize;
            if &haystack[start + 1..start + nlen] == rest {
                return Some(start);
            }
            mask &= mask - 1;
        }
    }
    let base = chunks.len() * 8;
    for (idx, &b) in tail.iter().enumerate() {
        let start = base + idx;
        if b == first && &haystack[start + 1..start + nlen] == rest {
            return Some(start);
        }
    }
    None
}

const MAX_TYPE6_LEN: usize = 10;
const TYPE6_POOL_LEN: usize = 294;

struct Type6Table {
    pool: [u8; TYPE6_POOL_LEN],
    off: [u16; MAX_TYPE6_LEN + 1],
    len: [u8; MAX_TYPE6_LEN + 1],
}

const fn build_type6_table(tags: &[&str]) -> Type6Table {
    let mut pool = [0u8; TYPE6_POOL_LEN];
    let mut off = [0u16; MAX_TYPE6_LEN + 1];
    let mut len = [0u8; MAX_TYPE6_LEN + 1];
    let mut cursor = 0usize;
    let mut packed = 0usize;
    let mut tag_len = 1usize;
    while tag_len <= MAX_TYPE6_LEN {
        assert!(cursor <= u16::MAX as usize);
        off[tag_len] = cursor as u16;
        let mut count = 0usize;
        let mut idx = 0usize;
        while idx < tags.len() {
            let bytes = tags[idx].as_bytes();
            if bytes.len() == tag_len {
                assert!(cursor + tag_len <= TYPE6_POOL_LEN);
                let mut k = 0usize;
                while k < tag_len {
                    pool[cursor + k] = bytes[k];
                    k += 1;
                }
                cursor += tag_len;
                count += 1;
            }
            idx += 1;
        }
        assert!(count <= u8::MAX as usize);
        len[tag_len] = count as u8;
        packed += count;
        tag_len += 1;
    }
    assert!(packed == tags.len());
    assert!(cursor == TYPE6_POOL_LEN);
    Type6Table { pool, off, len }
}

const TYPE6_TABLE: Type6Table = build_type6_table(TYPE6_TAGS);
static TYPE6_POOL: [u8; TYPE6_POOL_LEN] = TYPE6_TABLE.pool;
static TYPE6_BUCKET_OFF: [u16; MAX_TYPE6_LEN + 1] = TYPE6_TABLE.off;
static TYPE6_BUCKET_LEN: [u8; MAX_TYPE6_LEN + 1] = TYPE6_TABLE.len;

/// Compile-time source list of the 62 CommonMark §4.6 type-6 HTML block tags (sorted ASCII
/// lowercase). Never referenced at runtime; packed into [`TYPE6_POOL`] with zero relocations.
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

#[cfg(test)]
#[path = "html_table_fast_tests.rs"]
mod html_table_fast_tests;
