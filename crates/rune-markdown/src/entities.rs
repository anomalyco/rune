//! Full WHATWG HTML5 named (2,125-entry) and numeric character reference decoder.

use alloc::borrow::Cow;
use alloc::string::{String, ToString};

/// A decoded HTML character reference.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DecodedEntity {
    Str(&'static str),
    Char(char),
}

impl DecodedEntity {
    pub(crate) fn push_to(self, out: &mut String) {
        match self {
            Self::Str(s) => out.push_str(s),
            Self::Char(c) => out.push(c),
        }
    }

    pub(crate) fn into_cow(self) -> Cow<'static, str> {
        match self {
            Self::Str(s) => Cow::Borrowed(s),
            Self::Char(c) => Cow::Owned(c.to_string()),
        }
    }
}

/// Decodes a CommonMark §2.5 entity or numeric character reference at the start of `src`
/// (which must begin with `'&'`). Returns the decoded value and the total byte length
/// consumed, including the leading `'&'` and trailing `';'`.
pub(crate) fn decode_entity(src: &str) -> Option<(DecodedEntity, usize)> {
    let bytes = src.as_bytes();
    if bytes.len() < 4 || bytes[0] != b'&' {
        return None;
    }
    if bytes[1] == b'#' {
        if bytes[2] == b'x' || bytes[2] == b'X' {
            let mut val = 0u32;
            let mut digits = 0usize;
            let mut i = 3usize;
            while i < bytes.len() && digits < 6 {
                let d = match bytes[i] {
                    b'0'..=b'9' => u32::from(bytes[i] - b'0'),
                    b'a'..=b'f' => u32::from(bytes[i] - b'a') + 10,
                    b'A'..=b'F' => u32::from(bytes[i] - b'A') + 10,
                    _ => break,
                };
                val = (val << 4) | d;
                digits += 1;
                i += 1;
            }
            if digits == 0 || bytes.get(i) != Some(&b';') {
                return None;
            }
            return Some((DecodedEntity::Char(scalar_or_replacement(val)), i + 1));
        }
        let mut val = 0u32;
        let mut digits = 0usize;
        let mut i = 2usize;
        while i < bytes.len() && digits < 7 {
            let b = bytes[i];
            if !b.is_ascii_digit() {
                break;
            }
            val = val * 10 + u32::from(b - b'0');
            digits += 1;
            i += 1;
        }
        if digits == 0 || bytes.get(i) != Some(&b';') {
            return None;
        }
        return Some((DecodedEntity::Char(scalar_or_replacement(val)), i + 1));
    }
    if !bytes[1].is_ascii_alphabetic() {
        return None;
    }
    let mut i = 2usize;
    let limit = bytes.len().min(33);
    while i < limit && bytes[i].is_ascii_alphanumeric() {
        i += 1;
    }
    if i < 3 || bytes.get(i) != Some(&b';') {
        return None;
    }
    let name = &src[1..i];
    let idx = NAMED_ENTITIES.binary_search_by_key(&name, |&(k, _)| k).ok()?;
    Some((DecodedEntity::Str(NAMED_ENTITIES[idx].1), i + 1))
}

#[inline]
fn scalar_or_replacement(code: u32) -> char {
    if code == 0 {
        '\u{FFFD}'
    } else {
        char::from_u32(code).unwrap_or('\u{FFFD}')
    }
}

/// Full WHATWG HTML5 named character reference table (2,125 entries, without `&` / `;`),
/// strictly sorted in ASCII lexicographical order for binary search.
const NAMED_ENTITIES: &[(&str, &str)] = include!("entities.rs.inc");
