//! Byte-level tag scanning helpers for the HTML sanitizer and static diff extraction.

use super::local_tag_name;

pub(super) fn scan_tag_name_end(bytes: &[u8], start: usize) -> usize {
    let mut i = start;
    if !bytes.get(i).is_some_and(u8::is_ascii_alphabetic) {
        return start;
    }
    while i < bytes.len()
        && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'-' | b':' | b'_' | b'.'))
    {
        i += 1;
    }
    i
}

pub(crate) fn starts_with_tag_ci(bytes: &[u8], start: usize, tag: &[u8]) -> bool {
    let Some(slice) = bytes.get(start..start + tag.len()) else {
        return false;
    };
    if !slice.eq_ignore_ascii_case(tag) {
        return false;
    }
    match bytes.get(start + tag.len()) {
        None => true,
        Some(&b) => b.is_ascii_whitespace() || matches!(b, b'>' | b'/'),
    }
}

/// Scans for the end of an opening tag, opening quoted attribute values only after `=`
/// (with optional intervening ASCII whitespace) so stray quotes like `<p a">b">` cannot swallow
/// the closing `>`.
pub(super) fn scan_tag_end(bytes: &[u8], mut i: usize, stop_at_lt: bool) -> Option<usize> {
    let mut quote: Option<u8> = None;
    let mut expect_val = false;
    while i < bytes.len() {
        let b = bytes[i];
        match quote {
            Some(q) if b == q => {
                quote = None;
                expect_val = false;
            }
            Some(_) => {}
            None if b == b'>' => return Some(i),
            None if stop_at_lt && b == b'<' => return Some(i),
            None if b == b'=' => expect_val = true,
            None if expect_val && (b == b'"' || b == b'\'') => {
                quote = Some(b);
                expect_val = false;
            }
            None if expect_val && b.is_ascii_whitespace() => {}
            None => expect_val = false,
        }
        i += 1;
    }
    None
}

/// HTML5 closing tags have no quoted attribute values; terminate at the very first `>` or `<`.
pub(super) fn find_closing_tag_delim(bytes: &[u8], i: usize) -> Option<usize> {
    bytes[i..]
        .iter()
        .position(|&b| b == b'>' || b == b'<')
        .map(|rel| i + rel)
}

/// Byte length of an HTML5 comment starting with `<!--`, including abrupt `<!-->` / `<!--->`
/// and `--!>` closers.
pub(super) fn comment_end(rest: &str) -> Option<usize> {
    if rest.starts_with("<!-->") {
        return Some(5);
    }
    if rest.starts_with("<!--->") {
        return Some(6);
    }
    let body = rest.get(4..)?;
    let bytes = body.as_bytes();
    let mut j = 0;
    while j + 2 < bytes.len() {
        if bytes[j] == b'-' && bytes[j + 1] == b'-' {
            if bytes[j + 2] == b'>' {
                return Some(4 + j + 3);
            }
            if bytes[j + 2] == b'!' && bytes.get(j + 3) == Some(&b'>') {
                return Some(4 + j + 4);
            }
        }
        j += 1;
    }
    None
}

pub(crate) fn starts_with_cdata_ci(bytes: &[u8], i: usize) -> bool {
    bytes
        .get(i..)
        .is_some_and(|rest| rest.len() >= 9 && rest[..9].eq_ignore_ascii_case(b"<![cdata["))
}

/// Scans past a `<![CDATA[...]]>` section starting at `i` without quote state, returning the
/// byte offset immediately after `]]>` or `None` if unclosed.
pub(crate) fn find_cdata_end(text: &str, i: usize) -> Option<usize> {
    text.get(i + 9..)?.find("]]>").map(|end| i + 9 + end + 3)
}

pub(crate) fn find_tag_end(bytes: &[u8], i: usize) -> Option<usize> {
    scan_tag_end(bytes, i, false)
}

pub(crate) fn find_closing_tag_end_ci(bytes: &[u8], start: usize, tag: &[u8]) -> Option<usize> {
    find_closing_tag_span_ci(bytes, start, tag).map(|(_, end)| end)
}

pub(crate) fn find_closing_tag_span_ci(
    bytes: &[u8],
    mut i: usize,
    tag: &[u8],
) -> Option<(usize, usize)> {
    while i + 2 + tag.len() <= bytes.len() {
        if bytes[i] == b'<' && bytes[i + 1] == b'/' {
            let name_end = scan_tag_name_end(bytes, i + 2);
            if name_end > i + 2
                && local_tag_name(&bytes[i + 2..name_end]).eq_ignore_ascii_case(tag)
                && bytes
                    .get(name_end)
                    .is_none_or(|&b| b.is_ascii_whitespace() || matches!(b, b'>' | b'/'))
            {
                let end = find_closing_tag_delim(bytes, name_end)?;
                if bytes[end] == b'>' {
                    return Some((i, end + 1));
                }
            }
        }
        i += 1;
    }
    None
}
