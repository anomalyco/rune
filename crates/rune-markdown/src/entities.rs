//! Full WHATWG HTML5 named (2,125-entry) and numeric character reference decoder.

use alloc::borrow::Cow;
use alloc::string::{String, ToString};
use core::cmp::Ordering;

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
    let value = lookup_named(&bytes[1..i])?;
    Some((DecodedEntity::Str(value), i + 1))
}

#[inline]
fn scalar_or_replacement(code: u32) -> char {
    if code == 0 {
        '\u{FFFD}'
    } else {
        char::from_u32(code).unwrap_or('\u{FFFD}')
    }
}

/// Mask for the 13-bit UTF-8 byte offset packed into each `VAL_SPANS` entry (`0..8192`).
const VAL_OFFSET_MASK: usize = 0x1FFF;

/// Bit shift for the 3-bit `len - 1` field packed into each `VAL_SPANS` entry (`1..=8` bytes).
const VAL_LEN_SHIFT: u32 = 13;

#[inline]
fn entry_name(idx: usize) -> &'static [u8] {
    let start = usize::from(NAME_OFFSETS[idx]);
    let end = usize::from(NAME_OFFSETS[idx + 1]);
    &ENTITY_NAMES[start..end]
}

#[inline]
fn entry_value(idx: usize) -> &'static str {
    let span = usize::from(VAL_SPANS[idx]);
    let off = span & VAL_OFFSET_MASK;
    let len = (span >> VAL_LEN_SHIFT) + 1;
    &ENTITY_VALS[off..off + len]
}

/// Looks up an HTML5 named character reference (without `&` or `;`) via binary search over
/// the strictly sorted ASCII table.
fn lookup_named(name: &[u8]) -> Option<&'static str> {
    let mut lo = 0usize;
    let mut hi = ENTITY_COUNT;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        match entry_name(mid).cmp(name) {
            Ordering::Less => lo = mid + 1,
            Ordering::Greater => hi = mid,
            Ordering::Equal => return Some(entry_value(mid)),
        }
    }
    None
}

// Full WHATWG HTML5 named character reference table (2,125 entries, without `&` / `;`),
// strictly sorted in ASCII lexicographical order and packed into pointer-free `u16` tables.
include!("entities.rs.inc");

#[cfg(test)]
mod tests {
    use alloc::string::String;
    use core::str;

    use super::{
        DecodedEntity, ENTITY_COUNT, ENTITY_NAMES, ENTITY_VALS, NAME_OFFSETS, VAL_LEN_SHIFT,
        VAL_OFFSET_MASK, VAL_SPANS, decode_entity, entry_name, entry_value, lookup_named,
    };

    #[test]
    fn packed_table_invariants_and_round_trip() {
        assert_eq!(ENTITY_COUNT, 2125);
        assert_eq!(NAME_OFFSETS.len(), ENTITY_COUNT + 1);
        assert_eq!(VAL_SPANS.len(), ENTITY_COUNT);
        assert_eq!(NAME_OFFSETS[0], 0);
        assert_eq!(usize::from(NAME_OFFSETS[ENTITY_COUNT]), ENTITY_NAMES.len());

        let mut prev: Option<&[u8]> = None;
        let mut wrapped = String::with_capacity(33);
        for idx in 0..ENTITY_COUNT {
            let start = usize::from(NAME_OFFSETS[idx]);
            let end = usize::from(NAME_OFFSETS[idx + 1]);
            assert!(start < end, "empty or inverted name span at index {idx}");

            let name = entry_name(idx);
            assert!(name.is_ascii(), "non-ASCII entity name at index {idx}");
            assert!(
                name.iter().all(u8::is_ascii_alphanumeric),
                "non-alphanumeric entity name at index {idx}"
            );
            let name_str = str::from_utf8(name).expect("ASCII name is valid UTF-8");
            if let Some(prev_name) = prev {
                assert!(
                    prev_name < name,
                    "entity table out of order at index {idx}: {prev_name:?} >= {name:?}"
                );
            }
            prev = Some(name);

            let span = usize::from(VAL_SPANS[idx]);
            let off = span & VAL_OFFSET_MASK;
            let len = (span >> VAL_LEN_SHIFT) + 1;
            assert!(
                off + len <= ENTITY_VALS.len(),
                "value span out of bounds at index {idx}"
            );
            let val = entry_value(idx);
            assert!(!val.is_empty(), "empty entity value at index {idx}");
            assert_eq!(
                lookup_named(name),
                Some(val),
                "lookup mismatch for {name_str}"
            );

            wrapped.clear();
            wrapped.push('&');
            wrapped.push_str(name_str);
            wrapped.push(';');
            assert_eq!(
                decode_entity(&wrapped),
                Some((DecodedEntity::Str(val), wrapped.len())),
                "decode_entity mismatch for {wrapped}"
            );
        }
    }

    #[test]
    fn named_entity_spot_checks() {
        assert_eq!(entry_name(0), b"AElig");
        assert_eq!(entry_name(ENTITY_COUNT - 1), b"zwnj");

        let cases = [
            ("amp", "&"),
            ("AMP", "&"),
            ("lt", "<"),
            ("gt", ">"),
            ("quot", "\""),
            ("QUOT", "\""),
            ("nbsp", "\u{00A0}"),
            ("copy", "\u{00A9}"),
            ("NewLine", "\n"),
            ("Tab", "\t"),
            ("bsol", "\\"),
            ("NotEqualTilde", "\u{2242}\u{0338}"),
            ("ThickSpace", "\u{205F}\u{200A}"),
            ("CounterClockwiseContourIntegral", "\u{2233}"),
            ("AElig", "\u{00C6}"),
            ("aelig", "\u{00E6}"),
            ("zwj", "\u{200D}"),
            ("zwnj", "\u{200C}"),
        ];
        for (name, expected) in cases {
            assert_eq!(
                lookup_named(name.as_bytes()),
                Some(expected),
                "unexpected value for {name}"
            );
        }

        for missing in [
            "",
            " ",
            "~",
            "amp;",
            "notanentity",
            "0",
            "AElig2",
            "zwnj2",
            "CounterClockwiseContourIntegralX",
        ] {
            assert_eq!(
                lookup_named(missing.as_bytes()),
                None,
                "unexpected hit for {missing:?}"
            );
        }

        assert_eq!(
            decode_entity("&amp;rest"),
            Some((DecodedEntity::Str("&"), 5))
        );
        assert_eq!(decode_entity("&amp"), None);
        assert_eq!(decode_entity("&;"), None);
        assert_eq!(decode_entity("&a;"), None);
        assert_eq!(decode_entity("&notanentity;"), None);
        assert_eq!(
            decode_entity("&CounterClockwiseContourIntegral;"),
            Some((DecodedEntity::Str("\u{2233}"), 33))
        );
        assert_eq!(decode_entity("&CounterClockwiseContourIntegralX;"), None);
        assert_eq!(decode_entity("&#38;"), Some((DecodedEntity::Char('&'), 5)));
        assert_eq!(decode_entity("&#x26;"), Some((DecodedEntity::Char('&'), 6)));
    }
}
