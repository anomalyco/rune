//! First-party `#![forbid(unsafe_code)]` CSS parsers for `font-family`, `font-feature-settings`,
//! and `font-variation-settings`, feeding [`crate::engine`] types directly without `parlance`.

use std::borrow::Cow;

use crate::engine_types::{Feature, Variation};
use crate::locale::GenericFamily;

/// One entry from a CSS `font-family` list: either a named family or a CSS generic family keyword.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum FontFamilyName<'a> {
    Named(Cow<'a, str>),
    Generic(GenericFamily),
}

impl<'a> FontFamilyName<'a> {
    #[inline]
    pub const fn named(name: &'a str) -> Self {
        Self::Named(Cow::Borrowed(name))
    }


    /// Parses a comma-separated CSS `font-family` list, yielding `Ok(entry)` for valid items and
    /// `Err(())` for invalid items (matching CSS Fonts 4 identifier and string grammar).
    pub fn parse_css_list(input: &'a str) -> impl Iterator<Item = Result<Self, ()>> + 'a {
        CssListIter::new(input, parse_family_entry)
    }
}

/// Parses a CSS `font-feature-settings` list into [`Feature`]s, stopping at the first syntax
/// error when consumed with `.map_while(Result::ok)` or skipping errors with `.flatten()`.
pub fn parse_css_feature_list(input: &str) -> impl Iterator<Item = Result<Feature, ()>> + '_ {
    CssFeatureIter::new(input)
}

/// Parses a CSS `font-variation-settings` list into [`Variation`]s.
pub fn parse_css_variation_list(input: &str) -> impl Iterator<Item = Result<Variation, ()>> + '_ {
    CssVariationIter::new(input)
}

/// Parses a CSS generic family keyword (ASCII case-insensitive).
pub fn parse_generic_family(ident: &str) -> Option<GenericFamily> {
    let b = ident.as_bytes();
    if b.len() < 4 || b.len() > 16 {
        return None;
    }
    let mut lower = [0u8; 16];
    for (dst, &src) in lower.iter_mut().zip(b) {
        *dst = src.to_ascii_lowercase();
    }
    match &lower[..b.len()] {
        b"serif" => Some(GenericFamily::Serif),
        b"sans-serif" => Some(GenericFamily::SansSerif),
        b"monospace" => Some(GenericFamily::Monospace),
        b"cursive" => Some(GenericFamily::Cursive),
        b"fantasy" => Some(GenericFamily::Fantasy),
        b"system-ui" => Some(GenericFamily::SystemUi),
        b"ui-serif" => Some(GenericFamily::UiSerif),
        b"ui-sans-serif" => Some(GenericFamily::UiSansSerif),
        b"ui-monospace" => Some(GenericFamily::UiMonospace),
        b"ui-rounded" => Some(GenericFamily::UiRounded),
        b"emoji" => Some(GenericFamily::Emoji),
        b"math" => Some(GenericFamily::Math),
        b"fangsong" => Some(GenericFamily::FangSong),
        _ => None,
    }
}

#[inline]
fn is_css_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0C)
}

#[inline]
fn skip_ws(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && is_css_ws(bytes[i]) {
        i += 1;
    }
    i
}

fn parse_css_escape(s: &str, mut i: usize) -> Option<(char, usize)> {
    let bytes = s.as_bytes();
    if i >= bytes.len() {
        return None;
    }
    let b = bytes[i];
    if b == b'\n' || b == b'\r' || b == 0x0C {
        return None;
    }
    if b.is_ascii_hexdigit() {
        let start = i;
        let end = (i + 6).min(bytes.len());
        let mut val: u32 = 0;
        while i < end && bytes[i].is_ascii_hexdigit() {
            let d = match bytes[i] {
                b'0'..=b'9' => (bytes[i] - b'0') as u32,
                b'a'..=b'f' => (bytes[i] - b'a' + 10) as u32,
                b'A'..=b'F' => (bytes[i] - b'A' + 10) as u32,
                _ => break,
            };
            val = (val << 4) | d;
            i += 1;
        }
        debug_assert!(i > start);
        if i < bytes.len() {
            if bytes[i] == b'\r' && bytes.get(i + 1) == Some(&b'\n') {
                i += 2;
            } else if is_css_ws(bytes[i]) {
                i += 1;
            }
        }
        let ch = if val == 0 || val > 0x10_FFFF || (0xD800..=0xDFFF).contains(&val) {
            '\u{FFFD}'
        } else {
            char::from_u32(val).unwrap_or('\u{FFFD}')
        };
        return Some((ch, i));
    }
    let ch = s[i..].chars().next()?;
    Some((ch, i + ch.len_utf8()))
}

fn parse_quoted_string<'a>(s: &'a str, start: usize) -> Option<(Cow<'a, str>, usize)> {
    let bytes = s.as_bytes();
    let quote = *bytes.get(start)?;
    if quote != b'"' && quote != b'\'' {
        return None;
    }
    let mut i = start + 1;
    let content_start = i;
    let mut owned: Option<String> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if b == quote {
            let res = match owned {
                Some(buf) => Cow::Owned(buf),
                None => Cow::Borrowed(&s[content_start..i]),
            };
            return Some((res, i + 1));
        }
        if b == b'\n' || b == b'\r' || b == 0x0C {
            return None;
        }
        if b == b'\\' {
            let buf = owned.get_or_insert_with(|| s[content_start..i].to_owned());
            i += 1;
            if i >= bytes.len() {
                return None;
            }
            if bytes[i] == b'\r' && bytes.get(i + 1) == Some(&b'\n') {
                i += 2;
            } else if matches!(bytes[i], b'\n' | b'\r' | 0x0C) {
                i += 1;
            } else {
                let (ch, next) = parse_css_escape(s, i)?;
                buf.push(ch);
                i = next;
            }
            continue;
        }
        if let Some(buf) = owned.as_mut() {
            let ch = s[i..].chars().next()?;
            buf.push(ch);
            i += ch.len_utf8();
        } else {
            i += 1;
        }
    }
    None
}

#[inline]
fn is_ident_start_byte(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || b >= 0x80
}

#[inline]
fn is_ident_char_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b >= 0x80
}

fn parse_ident<'a>(s: &'a str, start: usize, allow_leading_digit: bool) -> Option<(Cow<'a, str>, usize)> {
    let bytes = s.as_bytes();
    let b0 = *bytes.get(start)?;
    if b0 == b'-' {
        let b1 = *bytes.get(start + 1)?;
        if !(b1 == b'-' || b1 == b'\\' || is_ident_start_byte(b1)) {
            return None;
        }
        // CSS <custom-ident> forbids leading `--`.
        if b1 == b'-' {
            return None;
        }
    } else if !(b0 == b'\\' || is_ident_start_byte(b0) || (allow_leading_digit && b0.is_ascii_digit())) {
        return None;
    }
    let mut i = start;
    let mut owned: Option<String> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' {
            let buf = owned.get_or_insert_with(|| s[start..i].to_owned());
            let (ch, next) = parse_css_escape(s, i + 1)?;
            buf.push(ch);
            i = next;
        } else if is_ident_char_byte(b) {
            if let Some(buf) = owned.as_mut() {
                let ch = s[i..].chars().next()?;
                buf.push(ch);
                i += ch.len_utf8();
            } else {
                i += 1;
            }
        } else {
            break;
        }
    }
    if i == start {
        return None;
    }
    let res = match owned {
        Some(buf) => Cow::Owned(buf),
        None => Cow::Borrowed(&s[start..i]),
    };
    Some((res, i))
}

fn is_css_wide_keyword(s: &str) -> bool {
    s.eq_ignore_ascii_case("initial")
        || s.eq_ignore_ascii_case("inherit")
        || s.eq_ignore_ascii_case("unset")
        || s.eq_ignore_ascii_case("default")
        || s.eq_ignore_ascii_case("revert")
        || s.eq_ignore_ascii_case("revert-layer")
}

fn parse_family_entry<'a>(entry: &'a str) -> Result<FontFamilyName<'a>, ()> {
    let bytes = entry.as_bytes();
    let i = skip_ws(bytes, 0);
    if i >= bytes.len() {
        return Err(());
    }
    if bytes[i] == b'"' || bytes[i] == b'\'' {
        let (name, next) = parse_quoted_string(entry, i).ok_or(())?;
        let end = skip_ws(bytes, next);
        if end != bytes.len() {
            return Err(());
        }
        return Ok(FontFamilyName::Named(name));
    }
    let (first, mut pos) = parse_ident(entry, i, false).ok_or(())?;
    let mut ws_start = pos;
    pos = skip_ws(bytes, pos);
    if pos == bytes.len() {
        if is_css_wide_keyword(first.as_ref()) {
            return Err(());
        }
        if let Some(generic) = parse_generic_family(first.as_ref()) {
            return Ok(FontFamilyName::Generic(generic));
        }
        return Ok(FontFamilyName::Named(first));
    }
    // Multi-word unquoted family name: join identifiers with single spaces, borrowing when clean.
    let mut clean_slice = matches!(first, Cow::Borrowed(_));
    let mut owned: Option<String> = if clean_slice { None } else { Some(first.into_owned()) };
    let mut last_end = ws_start;
    while pos < bytes.len() {
        if clean_slice && (pos - ws_start != 1 || bytes[ws_start] != b' ') {
            owned = Some(entry[i..last_end].to_owned());
            clean_slice = false;
        }
        let (tok, next) = parse_ident(entry, pos, true).ok_or(())?;
        if clean_slice && matches!(tok, Cow::Owned(_)) {
            owned = Some(entry[i..last_end].to_owned());
            clean_slice = false;
        }
        if let Some(buf) = owned.as_mut() {
            buf.push(' ');
            buf.push_str(tok.as_ref());
        }
        last_end = next;
        ws_start = next;
        pos = skip_ws(bytes, next);
    }
    match owned {
        Some(buf) => Ok(FontFamilyName::Named(Cow::Owned(buf))),
        None => Ok(FontFamilyName::Named(Cow::Borrowed(&entry[i..last_end]))),
    }
}

struct CssListIter<'a, T, F> {
    input: &'a str,
    pos: usize,
    done: bool,
    parse: F,
    _marker: std::marker::PhantomData<T>,
}

impl<'a, T, F> CssListIter<'a, T, F> {
    fn new(input: &'a str, parse: F) -> Self {
        let done = input.trim().is_empty();
        Self { input, pos: 0, done, parse, _marker: std::marker::PhantomData }
    }
}

impl<'a, T, F: Fn(&'a str) -> Result<T, ()>> Iterator for CssListIter<'a, T, F> {
    type Item = Result<T, ()>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        let bytes = self.input.as_bytes();
        let start = self.pos;
        let mut i = start;
        let mut quote: u8 = 0;
        while i < bytes.len() {
            let b = bytes[i];
            if b == b'\\' {
                i += 1;
                if let Some(ch) = self.input[i..].chars().next() {
                    i += ch.len_utf8();
                }
                continue;
            }
            if quote != 0 {
                if b == quote {
                    quote = 0;
                }
            } else if b == b'"' || b == b'\'' {
                quote = b;
            } else if b == b',' {
                self.pos = i + 1;
                return Some((self.parse)(&self.input[start..i]));
            }
            i += 1;
        }
        self.done = true;
        self.pos = bytes.len();
        Some((self.parse)(&self.input[start..]))
    }
}

fn parse_opentype_tag(s: &str, start: usize) -> Option<([u8; 4], usize)> {
    let (raw, next) = parse_quoted_string(s, start)?;
    let bytes = raw.as_bytes();
    if bytes.len() != 4 || !bytes.iter().all(|&b| (0x20..=0x7E).contains(&b)) {
        return None;
    }
    Some(([bytes[0], bytes[1], bytes[2], bytes[3]], next))
}

fn parse_feature_entry(entry: &str) -> Result<Feature, ()> {
    let bytes = entry.as_bytes();
    let i = skip_ws(bytes, 0);
    let (tag, next) = parse_opentype_tag(entry, i).ok_or(())?;
    let val_start = skip_ws(bytes, next);
    if val_start == bytes.len() {
        return Ok(Feature::new(tag, 1));
    }
    let mut val_end = val_start;
    while val_end < bytes.len() && !is_css_ws(bytes[val_end]) {
        val_end += 1;
    }
    if skip_ws(bytes, val_end) != bytes.len() {
        return Err(());
    }
    let tok = &entry[val_start..val_end];
    let value = if tok.eq_ignore_ascii_case("on") {
        1
    } else if tok.eq_ignore_ascii_case("off") {
        0
    } else if !tok.is_empty() && tok.bytes().all(|b| b.is_ascii_digit()) {
        tok.parse::<u16>().map_err(|_| ())?
    } else {
        return Err(());
    };
    Ok(Feature::new(tag, value))
}

struct CssFeatureIter<'a> {
    inner: CssListIter<'a, Feature, fn(&'a str) -> Result<Feature, ()>>,
}

impl<'a> CssFeatureIter<'a> {
    fn new(input: &'a str) -> Self {
        let trimmed = input.trim();
        let effective = if trimmed.eq_ignore_ascii_case("normal") { "" } else { input };
        Self { inner: CssListIter::new(effective, parse_feature_entry) }
    }
}

impl Iterator for CssFeatureIter<'_> {
    type Item = Result<Feature, ()>;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        self.inner.next()
    }
}

fn parse_variation_entry(entry: &str) -> Result<Variation, ()> {
    let bytes = entry.as_bytes();
    let i = skip_ws(bytes, 0);
    let (tag, next) = parse_opentype_tag(entry, i).ok_or(())?;
    let val_start = skip_ws(bytes, next);
    if val_start == bytes.len() {
        return Err(());
    }
    let mut val_end = val_start;
    while val_end < bytes.len() && !is_css_ws(bytes[val_end]) {
        val_end += 1;
    }
    if skip_ws(bytes, val_end) != bytes.len() {
        return Err(());
    }
    let value: f32 = entry[val_start..val_end].parse().map_err(|_| ())?;
    if !value.is_finite() {
        return Err(());
    }
    Ok(Variation::new(tag, value))
}

struct CssVariationIter<'a> {
    inner: CssListIter<'a, Variation, fn(&'a str) -> Result<Variation, ()>>,
}

impl<'a> CssVariationIter<'a> {
    fn new(input: &'a str) -> Self {
        let trimmed = input.trim();
        let effective = if trimmed.eq_ignore_ascii_case("normal") { "" } else { input };
        Self { inner: CssListIter::new(effective, parse_variation_entry) }
    }
}

impl Iterator for CssVariationIter<'_> {
    type Item = Result<Variation, ()>;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        self.inner.next()
    }
}

#[cfg(test)]
#[path = "css_tests.rs"]
mod tests;
