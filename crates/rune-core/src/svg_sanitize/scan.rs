#![forbid(unsafe_code)]
//! Single-pass iterative XML prolog, comment, tag, entity validator, and attribute escaper for
//! [`super::sanitize_svg`].
//!
//! Comments and declarations are recognized only in character-data position, so constructs such as
//! `<pa<!-- x -->th/>`, `<path <!-- x --> d="M0 0"/>`, and comments inside quoted attributes are
//! rejected immediately without copying the input document.

use std::borrow::Cow;

use super::{SanitizeResult, SvgDiagnostic, SvgDiagnosticKind};

/// Bytes that end an opening-tag or attribute name besides ASCII whitespace.
const NAME_STOPS: &[u8] = b"/<=>\"'";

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
fn skip_ws(bytes: &[u8], i: usize) -> usize {
    i + bytes[i.min(bytes.len())..]
        .iter()
        .take_while(|b| b.is_ascii_whitespace())
        .count()
}

/// Index of the first ASCII whitespace or `stops` byte at or after `i`.
fn skip_name(bytes: &[u8], i: usize, stops: &[u8]) -> usize {
    let rest = &bytes[i.min(bytes.len())..];
    i + rest
        .iter()
        .take_while(|&&b| !b.is_ascii_whitespace() && !stops.contains(&b))
        .count()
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

    /// Returns the next XML token, or `Ok(None)` at EOF.
    ///
    /// For [`Token::Open`], clears and populates `attrs` in place so callers reuse one scratch
    /// buffer across tags.
    pub(super) fn next_token(
        &mut self,
        attrs: &mut Vec<(&'a str, Cow<'a, str>)>,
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

    /// Strict iterative opening-tag scan: stops names on quotes/angle brackets so malformed inputs
    /// like `<path a">b">` fail immediately, and requires ASCII whitespace before each attribute.
    fn scan_open_tag(
        &mut self,
        rem: &'a str,
        attrs: &mut Vec<(&'a str, Cow<'a, str>)>,
    ) -> SanitizeResult<Token<'a>> {
        attrs.clear();
        let bytes = rem.as_bytes();
        let mut i = skip_name(bytes, 1, NAME_STOPS);
        let name = &rem[1..i];
        if !is_xml_name(name) {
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
            i = skip_name(bytes, i, NAME_STOPS);
            let attr_name = &rem[attr_start..i];
            if !is_xml_name(attr_name) {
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
            i += 1;
            let val_start = i;
            while i < bytes.len() && bytes[i] != quote {
                if bytes[i] == b'<' {
                    return Err(attr_fault(name, attr_name, AttrFault::RawLt));
                }
                i += 1;
            }
            if i >= bytes.len() {
                return Err(attr_fault(name, attr_name, AttrFault::Unterminated));
            }
            let raw_val = &rem[val_start..i];
            i += 1;
            if attrs.len() >= self.max_attrs {
                return Err(SvgDiagnostic::err_element(
                    SvgDiagnosticKind::LimitExceeded,
                    name,
                    format!("too many attributes on <{name}> (limit {})", self.max_attrs),
                ));
            }
            if attrs.iter().any(|(k, _)| *k == attr_name) {
                return Err(attr_fault(name, attr_name, AttrFault::Duplicate));
            }
            attrs.push((attr_name, decode_entities(raw_val)?));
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
        i = skip_name(bytes, i, b"=\"'<>?");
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
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':' | '.'))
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

fn decode_entities(raw: &str) -> SanitizeResult<Cow<'_, str>> {
    if !raw.as_bytes().contains(&b'&') {
        return Ok(Cow::Borrowed(raw));
    }
    let mut out = String::with_capacity(raw.len());
    let tail = walk_entities(raw, |text, ch| {
        out.push_str(text);
        out.push(ch);
    })?;
    out.push_str(tail);
    Ok(Cow::Owned(out))
}
pub(super) fn emit_attrs(out: &mut String, attrs: &[(&str, String)]) {
    for (k, v) in attrs {
        out.push(' ');
        out.push_str(k);
        out.push_str("=\"");
        escape_xml_attr(out, v);
        out.push('"');
    }
}

fn escape_xml_attr(out: &mut String, val: &str) {
    let bytes = val.as_bytes();
    let mut start = 0;
    for (i, &b) in bytes.iter().enumerate() {
        let esc = match b {
            b'&' => "&amp;",
            b'<' => "&lt;",
            b'>' => "&gt;",
            b'"' => "&quot;",
            b'\'' => "&apos;",
            _ => continue,
        };
        if start < i {
            out.push_str(&val[start..i]);
        }
        out.push_str(esc);
        start = i + 1;
    }
    if start < bytes.len() {
        out.push_str(&val[start..]);
    }
}
