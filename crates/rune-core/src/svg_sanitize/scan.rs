#![forbid(unsafe_code)]
//! Single-pass iterative XML prolog, comment, tag, entity validator, and attribute escaper for
//! [`super::sanitize_svg`].
//!
//! Comments and declarations are recognized only in character-data position, so constructs such as
//! `<pa<!-- x -->th/>`, `<path <!-- x --> d="M0 0"/>`, and comments inside quoted attributes are
//! rejected immediately without copying the input document.

#[cfg(test)]
use std::borrow::Cow;
use std::ops::Range;

use super::scratch::{AttrBuf, RawAttrBuf, RawAttrVal};
use super::{SanitizeResult, SvgDiagnostic, SvgDiagnosticKind};

const SWAR_LO: u64 = 0x0101_0101_0101_0101u64;
const SWAR_HI: u64 = 0x8080_8080_8080_8080u64;
const SWAR_LO7: u64 = 0x7f7f_7f7f_7f7f_7f7fu64;

const BIT_WS: u8 = 1 << 0;
const BIT_TAG_STOP: u8 = 1 << 1;
const BIT_DECL_STOP: u8 = 1 << 2;
const BIT_NAME_START: u8 = 1 << 3;
const BIT_NAME_CONT: u8 = 1 << 4;

/// Per-byte XML token classification table in `.rodata` (all bytes `>= 0x80` are `0`).
static XML_BYTE_LUT: [u8; 256] = {
    let mut lut = [0u8; 256];
    let mut b = 0usize;
    while b < 256 {
        let byte = b as u8;
        let mut flags = 0u8;
        if byte.is_ascii_whitespace() {
            flags |= BIT_WS;
        }
        if matches!(byte, b'/' | b'<' | b'=' | b'>' | b'"' | b'\'') {
            flags |= BIT_TAG_STOP;
        }
        if matches!(byte, b'=' | b'"' | b'\'' | b'<' | b'>' | b'?') {
            flags |= BIT_DECL_STOP;
        }
        if byte.is_ascii_alphabetic() || byte == b'_' {
            flags |= BIT_NAME_START;
        }
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b':' | b'.') {
            flags |= BIT_NAME_CONT;
        }
        lut[b] = flags;
        b += 1;
    }
    lut
};

/// Sets bit 7 of each byte lane iff that lane equals `b` (strictly carry-free across lanes).
#[inline]
pub(super) const fn eq_byte(w: u64, b: u8) -> u64 {
    let x = w ^ ((b as u64) * SWAR_LO);
    !((x & SWAR_LO7).wrapping_add(SWAR_LO7) | x) & SWAR_HI
}

/// Returns the offset of the first byte matching `word_mask` / `byte_hit`, or `bytes.len()`.
#[inline]
pub(super) fn find_swar(
    bytes: &[u8],
    word_mask: impl Fn(u64) -> u64,
    byte_hit: impl Fn(u8) -> bool,
) -> usize {
    let (chunks, tail) = bytes.as_chunks::<8>();
    for (idx, chunk) in chunks.iter().enumerate() {
        let mask = word_mask(u64::from_le_bytes(*chunk));
        if mask != 0 {
            return idx * 8 + (mask.trailing_zeros() >> 3) as usize;
        }
    }
    let base = chunks.len() * 8;
    for (idx, &b) in tail.iter().enumerate() {
        if byte_hit(b) {
            return base + idx;
        }
    }
    bytes.len()
}

pub(super) enum Token<'a> {
    /// Opening (or self-closing) tag; decoded attributes are written into the scratch buffer
    /// passed to [`Scanner::next_token`].
    Open {
        name: &'a str,
        self_closing: bool,
    },
    Close(&'a str),
    Text(&'a str),
}

pub(super) struct Scanner<'a> {
    src: &'a str,
    pos: usize,
    max_attrs: usize,
    seen_xml_decl: bool,
    seen_comment: bool,
    seen_markup: bool,
    seen_non_ws_text: bool,
}

/// Fails with a document-level [`SvgDiagnosticKind::MalformedXml`] diagnostic.
fn malformed<T>(message: impl Into<String>) -> SanitizeResult<T> {
    Err(SvgDiagnostic::err_new(
        SvgDiagnosticKind::MalformedXml,
        message,
    ))
}

/// A malformed attribute in an opening tag, for [`attr_fault`].
#[derive(Clone, Copy)]
enum AttrFault {
    NoEquals,
    Unquoted,
    RawLt,
    Unterminated,
    Duplicate,
}

/// The [`SvgDiagnosticKind::MalformedXml`] diagnostic for attribute `attr` on `<name>`, its
/// message formatted out of line so the attribute scan loop stays small.
#[cold]
#[inline(never)]
fn attr_fault(name: &str, attr: &str, fault: AttrFault) -> Box<SvgDiagnostic> {
    let message = match fault {
        AttrFault::NoEquals => format!("expected '=' after attribute {attr:?} on <{name}>"),
        AttrFault::Unquoted => format!("attribute {attr:?} on <{name}> must be quoted"),
        AttrFault::RawLt => format!("unescaped '<' in attribute {attr:?} on <{name}>"),
        AttrFault::Unterminated => format!("unterminated attribute {attr:?} on <{name}>"),
        AttrFault::Duplicate => format!("duplicate attribute {attr:?} on <{name}>"),
    };
    SvgDiagnostic::err_attr(SvgDiagnosticKind::MalformedXml, name, attr, message)
}

/// Fails with a document-level [`SvgDiagnosticKind::DisallowedProlog`] diagnostic.
fn prolog<T>(message: impl Into<String>) -> SanitizeResult<T> {
    Err(SvgDiagnostic::err_new(
        SvgDiagnosticKind::DisallowedProlog,
        message,
    ))
}

/// Index of the first non-whitespace byte at or after `i`.
#[inline]
fn skip_ws(bytes: &[u8], i: usize) -> usize {
    let mut pos = i.min(bytes.len());
    while pos < bytes.len() && (XML_BYTE_LUT[bytes[pos] as usize] & BIT_WS) != 0 {
        pos += 1;
    }
    pos
}

/// Index of the first byte at or after `i` whose [`XML_BYTE_LUT`] entry intersects `mask`.
#[inline]
fn skip_until_mask(bytes: &[u8], i: usize, mask: u8) -> usize {
    let mut pos = i.min(bytes.len());
    while pos < bytes.len() && (XML_BYTE_LUT[bytes[pos] as usize] & mask) == 0 {
        pos += 1;
    }
    pos
}

/// Scans from `start` until the first ASCII whitespace or `BIT_TAG_STOP` byte, returning
/// `(end, is_valid_xml_name)` in a single pass.
#[inline]
fn scan_tag_name(bytes: &[u8], start: usize) -> (usize, bool) {
    let stop_mask = BIT_WS | BIT_TAG_STOP;
    let len = bytes.len();
    let mut i = start.min(len);
    if i >= len {
        return (i, false);
    }
    let first = XML_BYTE_LUT[bytes[i] as usize];
    if (first & stop_mask) != 0 {
        return (i, false);
    }
    let mut valid = (first & BIT_NAME_START) != 0;
    i += 1;
    while i < len {
        let flags = XML_BYTE_LUT[bytes[i] as usize];
        if (flags & stop_mask) != 0 {
            break;
        }
        valid &= (flags & BIT_NAME_CONT) != 0;
        i += 1;
    }
    (i, valid)
}

impl<'a> Scanner<'a> {
    pub(super) fn new(raw: &'a str, max_attrs: usize) -> Self {
        let src = raw.strip_prefix('\u{feff}').unwrap_or(raw);
        Self {
            src,
            pos: 0,
            max_attrs,
            seen_xml_decl: false,
            seen_comment: false,
            seen_markup: false,
            seen_non_ws_text: false,
        }
    }

    /// Returns the BOM-stripped source slice that [`RawAttrVal::Src`] ranges index into.
    #[inline]
    pub(super) fn source(&self) -> &'a str {
        self.src
    }

    /// Returns the next XML token, or `Ok(None)` at EOF.
    ///
    /// For [`Token::Open`], clears and populates `attrs` in place so callers reuse one scratch
    /// buffer across tags without allocating per-attribute strings.
    pub(super) fn next_token_into(
        &mut self,
        attrs: &mut RawAttrBuf,
    ) -> SanitizeResult<Option<Token<'a>>> {
        loop {
            if self.pos >= self.src.len() {
                return Ok(None);
            }
            let rem = &self.src[self.pos..];
            if !rem.starts_with('<') {
                let end = rem.find('<').unwrap_or(rem.len());
                let txt = &rem[..end];
                if !txt.trim().is_empty() {
                    self.seen_non_ws_text = true;
                }
                self.pos += end;
                return Ok(Some(Token::Text(txt)));
            }
            if let Some(comment) = rem.strip_prefix("<!--") {
                let Some(end) = comment.find("-->") else {
                    return malformed("unterminated XML comment");
                };
                let body = &comment[..end];
                if body.contains("--") || body.ends_with('-') {
                    return malformed("XML comment contains disallowed '--'");
                }
                self.seen_comment = true;
                self.pos += 4 + end + 3;
                continue;
            }
            if rem.starts_with("<!") {
                return prolog("XML DTD, entity declaration, or CDATA is not allowed");
            }
            if let Some(pi_rest) = rem.strip_prefix("<?") {
                let Some(end) = pi_rest.find("?>") else {
                    return malformed("unterminated processing instruction");
                };
                let pi = &pi_rest[..end];
                if self.seen_xml_decl
                    || self.seen_comment
                    || self.seen_markup
                    || self.seen_non_ws_text
                {
                    return prolog("XML processing instruction is not allowed");
                }
                validate_xml_decl(pi)?;
                self.seen_xml_decl = true;
                self.pos += 2 + end + 2;
                continue;
            }
            if rem.starts_with("</") {
                let Some(close) = rem.find('>') else {
                    return malformed("unterminated closing tag");
                };
                let inner = &rem[2..close];
                if inner.contains('<') {
                    return malformed("unexpected '<' in closing tag");
                }
                let name = inner.trim();
                if !is_xml_name(name) {
                    return malformed(format!("invalid closing tag name {name:?}"));
                }
                self.seen_markup = true;
                self.pos += close + 1;
                return Ok(Some(Token::Close(name)));
            }
            self.seen_markup = true;
            return self.scan_open_tag(rem, attrs).map(Some);
        }
    }

    #[cfg(test)]
    pub(super) fn next_token(
        &mut self,
        attrs: &mut Vec<(&'a str, Cow<'a, str>)>,
    ) -> SanitizeResult<Option<Token<'a>>> {
        let mut raw = RawAttrBuf::default();
        let tok = self.next_token_into(&mut raw)?;
        if matches!(tok, Some(Token::Open { .. })) {
            attrs.clear();
            for (name, val) in &raw.entries {
                let k = &self.src[name.start..name.end];
                let v = match val {
                    RawAttrVal::Src(r) => Cow::Borrowed(&self.src[r.start..r.end]),
                    RawAttrVal::Decoded(r) => Cow::Owned(raw.decoded[r.start..r.end].to_owned()),
                };
                attrs.push((k, v));
            }
        }
        Ok(tok)
    }

    /// Strict iterative opening-tag scan: stops names on quotes/angle brackets so malformed inputs
    /// like `<path a">b">` fail immediately, and requires ASCII whitespace before each attribute.
    fn scan_open_tag(
        &mut self,
        rem: &'a str,
        attrs: &mut RawAttrBuf,
    ) -> SanitizeResult<Token<'a>> {
        let base = self.pos;
        attrs.clear();
        let bytes = rem.as_bytes();
        let (mut i, name_valid) = scan_tag_name(bytes, 1);
        let name = &rem[1..i];
        if !name_valid {
            return malformed(format!("invalid opening tag name {name:?}"));
        }
        let element_err = |message: String| -> SanitizeResult<Token<'a>> {
            Err(SvgDiagnostic::err_element(
                SvgDiagnosticKind::MalformedXml,
                name,
                message,
            ))
        };
        loop {
            let ws_start = i;
            i = skip_ws(bytes, i);
            let saw_ws = i > ws_start;
            if i >= bytes.len() {
                return element_err(format!("unterminated opening tag <{name}>"));
            }
            if bytes[i] == b'>' {
                self.pos += i + 1;
                return Ok(Token::Open {
                    name,
                    self_closing: false,
                });
            }
            if bytes[i] == b'/' {
                if bytes.get(i + 1) != Some(&b'>') {
                    return element_err(format!("malformed self-closing tag <{name}/>"));
                }
                self.pos += i + 2;
                return Ok(Token::Open {
                    name,
                    self_closing: true,
                });
            }
            if !saw_ws {
                return element_err(format!("missing whitespace before attribute on <{name}>"));
            }
            let attr_start = i;
            let (attr_end, attr_valid) = scan_tag_name(bytes, i);
            i = attr_end;
            let attr_name = &rem[attr_start..i];
            if !attr_valid {
                return element_err(format!("invalid attribute name {attr_name:?} on <{name}>"));
            }
            i = skip_ws(bytes, i);
            if bytes.get(i) != Some(&b'=') {
                return Err(attr_fault(name, attr_name, AttrFault::NoEquals));
            }
            i = skip_ws(bytes, i + 1);
            let Some(&quote) = bytes.get(i).filter(|&&b| b == b'"' || b == b'\'') else {
                return Err(attr_fault(name, attr_name, AttrFault::Unquoted));
            };
            let val_start = i + 1;
            let hit = val_start
                + find_swar(
                    &bytes[val_start..],
                    |w| eq_byte(w, quote) | eq_byte(w, b'<') | eq_byte(w, b'&'),
                    |b| b == quote || b == b'<' || b == b'&',
                );
            let Some(&delim) = bytes.get(hit) else {
                return Err(attr_fault(name, attr_name, AttrFault::Unterminated));
            };
            let (val_end, saw_amp) = match delim {
                b'<' => return Err(attr_fault(name, attr_name, AttrFault::RawLt)),
                b'&' => {
                    let after_amp = hit + 1;
                    let end = after_amp
                        + find_swar(
                            &bytes[after_amp..],
                            |w| eq_byte(w, quote) | eq_byte(w, b'<'),
                            |b| b == quote || b == b'<',
                        );
                    match bytes.get(end) {
                        None => return Err(attr_fault(name, attr_name, AttrFault::Unterminated)),
                        Some(&b'<') => return Err(attr_fault(name, attr_name, AttrFault::RawLt)),
                        Some(_) => (end, true),
                    }
                }
                _ => (hit, false),
            };
            let raw_val = &rem[val_start..val_end];
            i = val_end + 1;
            if attrs.entries.len() >= self.max_attrs {
                return Err(SvgDiagnostic::err_element(
                    SvgDiagnosticKind::LimitExceeded,
                    name,
                    format!("too many attributes on <{name}> (limit {})", self.max_attrs),
                ));
            }
            if attrs.contains_key(self.src, attr_name) {
                return Err(attr_fault(name, attr_name, AttrFault::Duplicate));
            }
            let value = if saw_amp {
                RawAttrVal::Decoded(decode_entities_into(raw_val, &mut attrs.decoded)?)
            } else {
                RawAttrVal::Src((base + val_start)..(base + val_end))
            };
            attrs
                .entries
                .push(((base + attr_start)..(base + attr_end), value));
        }
    }
}

/// Validates a leading `<?xml ...?>` declaration body (`xml` followed by ASCII whitespace, then
/// `version` plus optional `encoding` and `standalone` pseudo-attributes). Rejects targets such as
/// `<?xml-stylesheet ...?>` whose prefix starts with `"xml"`.
fn validate_xml_decl(pi: &str) -> SanitizeResult<()> {
    let Some(after_xml) = pi.strip_prefix("xml") else {
        return prolog("XML processing instruction is not allowed");
    };
    let bytes = after_xml.as_bytes();
    if !bytes.first().is_some_and(u8::is_ascii_whitespace) {
        return prolog("XML processing instruction is not allowed");
    }
    let mut i = 0usize;
    let mut seen_version = false;
    let mut seen_encoding = false;
    let mut seen_standalone = false;
    loop {
        let ws_start = i;
        i = skip_ws(bytes, i);
        if i >= bytes.len() {
            break;
        }
        if i == ws_start {
            return prolog("malformed XML declaration");
        }
        let start = i;
        i = skip_until_mask(bytes, i, BIT_WS | BIT_DECL_STOP);
        let key = &after_xml[start..i];
        i = skip_ws(bytes, i);
        if bytes.get(i) != Some(&b'=') {
            return prolog("malformed XML declaration");
        }
        i = skip_ws(bytes, i + 1);
        let Some(&quote) = bytes.get(i).filter(|&&b| b == b'"' || b == b'\'') else {
            return prolog("malformed XML declaration attribute");
        };
        i += 1;
        let val_start = i;
        while i < bytes.len() && bytes[i] != quote {
            i += 1;
        }
        if i >= bytes.len() {
            return malformed("unterminated XML declaration attribute");
        }
        let val = &after_xml[val_start..i];
        i += 1;
        match key {
            "version" if !seen_version && matches!(val, "1.0" | "1.1") => seen_version = true,
            "encoding"
                if !seen_encoding
                    && (val.eq_ignore_ascii_case("utf-8")
                        || val.eq_ignore_ascii_case("us-ascii")
                        || val.eq_ignore_ascii_case("ascii")) =>
            {
                seen_encoding = true;
            }
            "standalone" if !seen_standalone && matches!(val, "yes" | "no") => {
                seen_standalone = true;
            }
            _ => return prolog(format!("disallowed XML declaration parameter {key:?}")),
        }
    }
    if !seen_version {
        return prolog("XML declaration missing version");
    }
    Ok(())
}

fn is_xml_name(s: &str) -> bool {
    let Some((&first, rest)) = s.as_bytes().split_first() else {
        return false;
    };
    (XML_BYTE_LUT[first as usize] & BIT_NAME_START) != 0
        && rest
            .iter()
            .all(|&b| (XML_BYTE_LUT[b as usize] & BIT_NAME_CONT) != 0)
}

/// Walks `raw`'s entity references, handing each preceding literal run and its decoded character
/// to `emit`, and returns the literal tail after the last reference.
fn walk_entities(raw: &str, mut emit: impl FnMut(&str, char)) -> SanitizeResult<&str> {
    let mut rest = raw;
    while let Some(i) = rest.find('&') {
        let after = &rest[i + 1..];
        let Some(semi) = after.find(';') else {
            return malformed("malformed XML entity");
        };
        let ch = match &after[..semi] {
            "amp" => '&',
            "lt" => '<',
            "gt" => '>',
            "quot" => '"',
            "apos" => '\'',
            ent => {
                return Err(SvgDiagnostic::err_new(
                    SvgDiagnosticKind::DisallowedEntity,
                    format!("disallowed XML entity &{ent};"),
                ));
            }
        };
        emit(&rest[..i], ch);
        rest = &after[semi + 1..];
    }
    Ok(rest)
}

pub(super) fn validate_entities(raw: &str) -> SanitizeResult<()> {
    walk_entities(raw, |_, _| {})?;
    Ok(())
}

fn decode_entities_into(raw: &str, out: &mut String) -> SanitizeResult<Range<usize>> {
    let start = out.len();
    match walk_entities(raw, |text, ch| {
        out.push_str(text);
        out.push(ch);
    }) {
        Ok(tail) => {
            out.push_str(tail);
            Ok(start..out.len())
        }
        Err(err) => {
            out.truncate(start);
            Err(err)
        }
    }
}

#[inline]
fn emit_attr_kv(out: &mut String, k: &str, v: &str) {
    out.push(' ');
    out.push_str(k);
    out.push_str("=\"");
    escape_xml_attr(out, v);
    out.push('"');
}

pub(super) fn emit_attr_buf(out: &mut String, attrs: &AttrBuf) {
    for (k, v) in attrs.iter() {
        emit_attr_kv(out, k, v);
    }
}

#[cfg(test)]
pub(super) fn emit_attrs(out: &mut String, attrs: &[(&str, String)]) {
    for (k, v) in attrs {
        emit_attr_kv(out, k, v);
    }
}

fn escape_xml_attr(out: &mut String, val: &str) {
    let bytes = val.as_bytes();
    let mut start = 0;
    while start < bytes.len() {
        let rel = find_swar(
            &bytes[start..],
            |w| {
                eq_byte(w, b'&')
                    | eq_byte(w, b'<')
                    | eq_byte(w, b'>')
                    | eq_byte(w, b'"')
                    | eq_byte(w, b'\'')
            },
            |b| matches!(b, b'&' | b'<' | b'>' | b'"' | b'\''),
        );
        let hit = start + rel;
        if rel > 0 {
            out.push_str(&val[start..hit]);
        }
        if hit >= bytes.len() {
            break;
        }
        let esc = match bytes[hit] {
            b'&' => "&amp;",
            b'<' => "&lt;",
            b'>' => "&gt;",
            b'"' => "&quot;",
            _ => "&apos;",
        };
        out.push_str(esc);
        start = hit + 1;
    }
}
