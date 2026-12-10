//! Pure-Rust locale-aware natural collation fallback.
//!
//! Used when no platform collator or usable locale data is available (minimal Linux containers
//! with only `C`/`POSIX`, static musl builds without `dlopen`, Android, runtimes without
//! `Intl.Collator`, or an error from a platform collator).
//!
//! Ordering is a strict weak order derived from two pure deterministic token streams per input:
//! 1. **Primary:** ASCII digit runs compared by numeric value (leading zeros ignored), Latin
//!    letters folded to base alphabet weights with language-specific tailorings (`tr`/`az`,
//!    `sv`/`fi`, `da`/`nb`/`nn`/`no`, `es`, `pl`, `cs`/`sk`, `hr`/`sl`/`bs`/`sr`, `lt`, `lv`,
//!    `et`, `hu`, `is`), fullwidth ASCII folded to halfwidth, and combining marks (`U+0300..=U+036F`)
//!    composed with common bases or skipped at primary level.
//! 2. **Secondary:** forward accent/variant comparison (`0` anchor per base element followed by
//!    non-zero mark ranks) so NFC and NFD forms agree (`"café"` == `"cafe\u{0301}"` before code-point
//!    tiebreak) and `"apfel" < "Äpfel" < "Arbeit"`.
//!
//! Callers break remaining ties with `a.cmp(b)`, giving a total, stable order with zero heap
//! allocations per comparison.

use std::cmp::Ordering;
use std::str::Chars;

use super::latin::{Lang, LatinMap, compose_latin, map_latin, mark_rank};

/// Compares `a` against `b` using case- and width-insensitive natural ordering tailored for `tag`
/// (a BCP 47 language tag, or `None` for the root Latin ordering). Returns `Ordering::Equal` for
/// strings that differ only in case, width, leading zeros, or NFC/NFD normalization; callers
/// resolve ties with code points.
pub(super) fn compare(a: &str, b: &str, tag: Option<&str>) -> Ordering {
    let lang = Lang::from_tag(tag);
    PrimaryIter::new(a, lang)
        .cmp(PrimaryIter::new(b, lang))
        .then_with(|| SecondaryIter::new(a, lang).cmp(SecondaryIter::new(b, lang)))
}

/// Compares two non-empty ASCII digit runs by numeric value, ignoring leading zeros.
pub(super) fn cmp_digits(a: &str, b: &str) -> Ordering {
    let ma = a.trim_start_matches('0');
    let mb = b.trim_start_matches('0');
    ma.len().cmp(&mb.len()).then_with(|| ma.cmp(mb))
}

/// Returns whether a BCP 47 tag uses Turkish/Azerbaijani dotted/dotless `I` case rules.
#[cfg(any(test, all(unix, not(target_vendor = "apple"), not(target_os = "android"))))]
pub(super) fn uses_turkish_case(tag: Option<&str>) -> bool {
    Lang::from_tag(tag) == Lang::Turkish
}

/// Appends the locale-aware lowercase UTF-8 encoding of `s` into `out`.
#[cfg(any(test, all(unix, not(target_vendor = "apple"), not(target_os = "android"))))]
pub(super) fn push_lowercase(s: &str, turkish: bool, out: &mut Vec<u8>) {
    if !turkish && s.is_ascii() {
        out.extend(s.bytes().map(|b| b.to_ascii_lowercase()));
        return;
    }
    out.reserve(s.len());
    let mut buf = [0u8; 4];
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if turkish {
            match c {
                'I' if chars.peek() == Some(&'\u{0307}') => {
                    chars.next();
                    out.push(b'i');
                    continue;
                }
                'I' => {
                    out.extend_from_slice('ı'.encode_utf8(&mut buf).as_bytes());
                    continue;
                }
                'İ' => {
                    out.push(b'i');
                    continue;
                }
                _ => {}
            }
        }
        if c.is_ascii() {
            out.push(c.to_ascii_lowercase() as u8);
        } else {
            for lc in c.to_lowercase() {
                out.extend_from_slice(lc.encode_utf8(&mut buf).as_bytes());
            }
        }
    }
}

/// Converts a BCP 47 language tag (e.g. `"en-US"`) into a NUL-terminated ICU locale id
/// (`b"en_US\0"`). Returns `None` if the tag contains unsupported bytes.
#[cfg(any(test, all(unix, not(target_vendor = "apple"), not(target_os = "android"))))]
pub(super) fn bcp47_to_icu_id(tag: &str) -> Option<Vec<u8>> {
    if tag.is_empty() || !tag.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
        return None;
    }
    Some(
        tag.bytes()
            .map(|b| if b == b'-' { b'_' } else { b })
            .chain([0])
            .collect(),
    )
}

/// Extracts a BCP 47-like language subtag from a POSIX locale environment variable (`LC_ALL`,
/// `LC_COLLATE`, `LANG`), returning `None` for empty, `C`, or `POSIX` locales.
#[cfg(any(test, all(unix, not(target_vendor = "apple"), not(target_os = "android"))))]
pub(super) fn parse_posix_lang(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    let base = trimmed.split(['.', '@']).next().unwrap_or("");
    if base.is_empty() || base.eq_ignore_ascii_case("C") || base.eq_ignore_ascii_case("POSIX") {
        return None;
    }
    if !base.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') {
        return None;
    }
    Some(base.replace('_', "-"))
}

/// Builds candidate NUL-terminated POSIX UTF-8 locale names for a BCP 47 tag (for `newlocale`).
#[cfg(any(test, all(unix, not(target_vendor = "apple"), not(target_os = "android"))))]
pub(super) fn posix_locale_candidates(tag: &str) -> Vec<Vec<u8>> {
    let mut parts = tag.split(['-', '_']).filter(|p| !p.is_empty());
    let Some(raw_lang) = parts.next() else {
        return Vec::new();
    };
    if !raw_lang.bytes().all(|b| b.is_ascii_alphabetic()) {
        return Vec::new();
    }
    let region: Option<[u8; 2]> = parts
        .find(|p| p.len() == 2 && p.bytes().all(|b| b.is_ascii_alphabetic()))
        .map(|r| {
            let b = r.as_bytes();
            [b[0].to_ascii_uppercase(), b[1].to_ascii_uppercase()]
        });

    let mut out = Vec::with_capacity(6);
    let mut push_pair = |reg: Option<&[u8; 2]>| {
        let extra = if reg.is_some() { 3 } else { 0 };
        for suffix in [".UTF-8", ".utf8"] {
            let mut bytes = Vec::with_capacity(raw_lang.len() + extra + suffix.len() + 1);
            bytes.extend(raw_lang.bytes().map(|b| b.to_ascii_lowercase()));
            if let Some(r) = reg {
                bytes.push(b'_');
                bytes.extend_from_slice(r);
            }
            bytes.extend_from_slice(suffix.as_bytes());
            bytes.push(0);
            if !out.contains(&bytes) {
                out.push(bytes);
            }
        }
    };

    if let Some(ref reg) = region {
        push_pair(Some(reg));
    }
    if let Some(default_reg) = default_region(raw_lang)
        && region.as_ref() != Some(default_reg)
    {
        push_pair(Some(default_reg));
    }
    push_pair(None);
    out
}

#[cfg(any(test, all(unix, not(target_vendor = "apple"), not(target_os = "android"))))]
fn default_region(lang: &str) -> Option<&'static [u8; 2]> {
    let [a, b] = lang.as_bytes() else {
        return None;
    };
    match &[a.to_ascii_lowercase(), b.to_ascii_lowercase()] {
        b"ar" => Some(b"EG"),
        b"az" => Some(b"AZ"),
        b"bg" => Some(b"BG"),
        b"bs" => Some(b"BA"),
        b"ca" => Some(b"ES"),
        b"cs" => Some(b"CZ"),
        b"da" => Some(b"DK"),
        b"de" => Some(b"DE"),
        b"el" => Some(b"GR"),
        b"en" => Some(b"US"),
        b"es" => Some(b"ES"),
        b"et" => Some(b"EE"),
        b"fi" => Some(b"FI"),
        b"fr" => Some(b"FR"),
        b"he" => Some(b"IL"),
        b"hi" => Some(b"IN"),
        b"hr" => Some(b"HR"),
        b"hu" => Some(b"HU"),
        b"id" => Some(b"ID"),
        b"is" => Some(b"IS"),
        b"it" => Some(b"IT"),
        b"ja" => Some(b"JP"),
        b"ko" => Some(b"KR"),
        b"lt" => Some(b"LT"),
        b"lv" => Some(b"LV"),
        b"nb" | b"no" => Some(b"NO"),
        b"nl" => Some(b"NL"),
        b"nn" => Some(b"NO"),
        b"pl" => Some(b"PL"),
        b"pt" => Some(b"PT"),
        b"ro" => Some(b"RO"),
        b"ru" => Some(b"RU"),
        b"sk" => Some(b"SK"),
        b"sl" => Some(b"SI"),
        b"sr" => Some(b"RS"),
        b"sv" => Some(b"SE"),
        b"th" => Some(b"TH"),
        b"tr" => Some(b"TR"),
        b"uk" => Some(b"UA"),
        b"vi" => Some(b"VN"),
        b"zh" => Some(b"CN"),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Primary & secondary token streams
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PrimaryToken<'a> {
    Control(u32),
    Punct(u32),
    Number(&'a str),
    Latin(u16),
    Other(u32),
}

impl Ord for PrimaryToken<'_> {
    fn cmp(&self, other: &Self) -> Ordering {
        use PrimaryToken::*;
        let rank = |t: &PrimaryToken<'_>| -> u8 {
            match t {
                Control(_) => 0,
                Punct(_) => 1,
                Number(_) => 2,
                Latin(_) => 3,
                Other(_) => 4,
            }
        };
        rank(self).cmp(&rank(other)).then_with(|| match (self, other) {
            (Control(a), Control(b)) | (Punct(a), Punct(b)) | (Other(a), Other(b)) => a.cmp(b),
            (Number(a), Number(b)) => cmp_digits(a, b),
            (Latin(a), Latin(b)) => a.cmp(b),
            _ => Ordering::Equal,
        })
    }
}

impl PartialOrd for PrimaryToken<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

struct PrimaryIter<'a> {
    rest: &'a str,
    lang: Lang,
    buf: [PrimaryToken<'a>; 4],
    pos: u8,
    len: u8,
}

impl<'a> PrimaryIter<'a> {
    fn new(rest: &'a str, lang: Lang) -> Self {
        Self {
            rest,
            lang,
            buf: [PrimaryToken::Control(0); 4],
            pos: 0,
            len: 0,
        }
    }

    fn push(&mut self, token: PrimaryToken<'a>) {
        let idx = self.len as usize;
        if idx < self.buf.len() {
            self.buf[idx] = token;
            self.len += 1;
        }
    }
}

impl<'a> Iterator for PrimaryIter<'a> {
    type Item = PrimaryToken<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if self.pos < self.len {
                let tok = self.buf[self.pos as usize];
                self.pos += 1;
                if self.pos == self.len {
                    self.pos = 0;
                    self.len = 0;
                }
                return Some(tok);
            }
            if self.rest.is_empty() {
                return None;
            }
            let first_byte = self.rest.as_bytes()[0];
            if first_byte.is_ascii_digit() {
                let end = self
                    .rest
                    .as_bytes()
                    .iter()
                    .position(|b| !b.is_ascii_digit())
                    .unwrap_or(self.rest.len());
                let (digits, tail) = self.rest.split_at(end);
                self.rest = tail;
                return Some(PrimaryToken::Number(digits));
            }
            let c = next_composed(&mut self.rest)?;
            if is_combining_mark(c) {
                continue;
            }
            match map_latin(c, self.lang) {
                LatinMap::Single(p, _) => return Some(PrimaryToken::Latin(p)),
                LatinMap::Pair(p1, p2, _) => {
                    self.push(PrimaryToken::Latin(p2));
                    return Some(PrimaryToken::Latin(p1));
                }
                LatinMap::None => {
                    if c.is_control() {
                        return Some(PrimaryToken::Control(c as u32));
                    }
                    if c.is_whitespace() || c.is_ascii_punctuation() {
                        return Some(PrimaryToken::Punct(c as u32));
                    }
                    for lc in c.to_lowercase() {
                        self.push(PrimaryToken::Other(lc as u32));
                    }
                }
            }
        }
    }
}

struct SecondaryIter<'a> {
    rest: &'a str,
    lang: Lang,
    buf: [u16; 4],
    pos: u8,
    len: u8,
}

impl<'a> SecondaryIter<'a> {
    fn new(rest: &'a str, lang: Lang) -> Self {
        Self {
            rest,
            lang,
            buf: [0; 4],
            pos: 0,
            len: 0,
        }
    }

    fn push(&mut self, weight: u16) {
        let idx = self.len as usize;
        if idx < self.buf.len() {
            self.buf[idx] = weight;
            self.len += 1;
        }
    }
}

impl Iterator for SecondaryIter<'_> {
    type Item = u16;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if self.pos < self.len {
                let w = self.buf[self.pos as usize];
                self.pos += 1;
                if self.pos == self.len {
                    self.pos = 0;
                    self.len = 0;
                }
                return Some(w);
            }
            if self.rest.is_empty() {
                return None;
            }
            if self.rest.as_bytes()[0].is_ascii_digit() {
                let end = self
                    .rest
                    .as_bytes()
                    .iter()
                    .position(|b| !b.is_ascii_digit())
                    .unwrap_or(self.rest.len());
                self.rest = &self.rest[end..];
                return Some(0);
            }
            let c = next_composed(&mut self.rest)?;
            if is_combining_mark(c) {
                return Some(mark_rank(c));
            }
            match map_latin(c, self.lang) {
                LatinMap::Single(_, 0) => return Some(0),
                LatinMap::Single(_, sec) => {
                    self.push(sec);
                    return Some(0);
                }
                LatinMap::Pair(_, _, sec) => {
                    self.push(0);
                    if sec != 0 {
                        self.push(sec);
                    }
                    return Some(0);
                }
                LatinMap::None => {
                    if c.is_control() || c.is_whitespace() || c.is_ascii_punctuation() {
                        return Some(0);
                    }
                    for _ in c.to_lowercase() {
                        self.push(0);
                    }
                }
            }
        }
    }
}

/// Reads the next scalar from `rest`, folding fullwidth ASCII to halfwidth and composing an ASCII
/// Latin base letter with an immediately following combining mark when a precomposed form exists.
fn next_composed(rest: &mut &str) -> Option<char> {
    let mut chars: Chars<'_> = rest.chars();
    let raw = chars.next()?;
    let c = fold_fullwidth(raw);
    *rest = chars.as_str();
    if c.is_ascii_alphabetic()
        && let Some(mark) = chars.next()
        && is_combining_mark(mark)
        && let Some(composed) = compose_latin(c, mark)
    {
        *rest = chars.as_str();
        return Some(composed);
    }
    Some(c)
}

#[inline]
fn fold_fullwidth(c: char) -> char {
    match c {
        '\u{3000}' => ' ',
        '\u{FF01}'..='\u{FF5E}' => char::from_u32(c as u32 - 0xFEE0).unwrap_or(c),
        _ => c,
    }
}

#[inline]
fn is_combining_mark(c: char) -> bool {
    matches!(c, '\u{0300}'..='\u{036F}')
}
