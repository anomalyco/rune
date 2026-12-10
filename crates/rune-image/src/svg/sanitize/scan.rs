#![forbid(unsafe_code)]
//! Single-pass iterative XML prolog, comment, tag, entity validator, and attribute escaper for
//! [`super::sanitize_svg`].
//!
//! Comments and declarations are recognized only in character-data position, so constructs such as
//! `<pa<!-- x -->th/>`, `<path <!-- x --> d="M0 0"/>`, and comments inside quoted attributes are
//! rejected immediately without copying the input document.

use super::{SanitizeResult, SvgDiagnostic, SvgDiagnosticKind};

pub(super) enum Token<'a> {
    Open {
        name: &'a str,
        attrs: Vec<(&'a str, String)>,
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

    pub(super) fn next_token(&mut self) -> SanitizeResult<Option<Token<'a>>> {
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
                    return Err(SvgDiagnostic::err_new(
                        SvgDiagnosticKind::MalformedXml,
                        "unterminated XML comment",
                    ));
                };
                let body = &comment[..end];
                if body.contains("--") || body.ends_with('-') {
                    return Err(SvgDiagnostic::err_new(
                        SvgDiagnosticKind::MalformedXml,
                        "XML comment contains disallowed '--'",
                    ));
                }
                self.seen_comment = true;
                self.pos += 4 + end + 3;
                continue;
            }
            if rem.starts_with("<!") {
                return Err(SvgDiagnostic::err_new(
                    SvgDiagnosticKind::DisallowedProlog,
                    "XML DTD, entity declaration, or CDATA is not allowed",
                ));
            }
            if let Some(pi_rest) = rem.strip_prefix("<?") {
                let Some(end) = pi_rest.find("?>") else {
                    return Err(SvgDiagnostic::err_new(
                        SvgDiagnosticKind::MalformedXml,
                        "unterminated processing instruction",
                    ));
                };
                let pi = &pi_rest[..end];
                if self.seen_xml_decl
                    || self.seen_comment
                    || self.seen_markup
                    || self.seen_non_ws_text
                {
                    return Err(SvgDiagnostic::err_new(
                        SvgDiagnosticKind::DisallowedProlog,
                        "XML processing instruction is not allowed",
                    ));
                }
                validate_xml_decl(pi)?;
                self.seen_xml_decl = true;
                self.pos += 2 + end + 2;
                continue;
            }
            if rem.starts_with("</") {
                let Some(close) = rem.find('>') else {
                    return Err(SvgDiagnostic::err_new(
                        SvgDiagnosticKind::MalformedXml,
                        "unterminated closing tag",
                    ));
                };
                let inner = &rem[2..close];
                if inner.contains('<') {
                    return Err(SvgDiagnostic::err_new(
                        SvgDiagnosticKind::MalformedXml,
                        "unexpected '<' in closing tag",
                    ));
                }
                let name = inner.trim();
                if !is_xml_name(name) {
                    return Err(SvgDiagnostic::err_new(
                        SvgDiagnosticKind::MalformedXml,
                        format!("invalid closing tag name {name:?}"),
                    ));
                }
                self.seen_markup = true;
                self.pos += close + 1;
                return Ok(Some(Token::Close(name)));
            }
            self.seen_markup = true;
            return self.scan_open_tag(rem).map(Some);
        }
    }

    /// Strict iterative opening-tag scan: stops names on quotes/angle brackets so malformed inputs
    /// like `<path a">b">` fail immediately, and requires ASCII whitespace before each attribute.
    fn scan_open_tag(&mut self, rem: &'a str) -> SanitizeResult<Token<'a>> {
        let bytes = rem.as_bytes();
        let mut i = 1usize;
        let name_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && !matches!(bytes[i], b'>' | b'/' | b'<' | b'=' | b'"' | b'\'')
        {
            i += 1;
        }
        let name = &rem[name_start..i];
        if !is_xml_name(name) {
            return Err(SvgDiagnostic::err_new(
                SvgDiagnosticKind::MalformedXml,
                format!("invalid opening tag name {name:?}"),
            ));
        }

        let mut attrs: Vec<(&'a str, String)> = Vec::new();
        loop {
            let ws_start = i;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            let saw_ws = i > ws_start;
            if i >= bytes.len() {
                return Err(SvgDiagnostic::err_element(
                    SvgDiagnosticKind::MalformedXml,
                    name,
                    format!("unterminated opening tag <{name}>"),
                ));
            }
            if bytes[i] == b'>' {
                self.pos += i + 1;
                return Ok(Token::Open {
                    name,
                    attrs,
                    self_closing: false,
                });
            }
            if bytes[i] == b'/' {
                if bytes.get(i + 1) != Some(&b'>') {
                    return Err(SvgDiagnostic::err_element(
                        SvgDiagnosticKind::MalformedXml,
                        name,
                        format!("malformed self-closing tag <{name}/>"),
                    ));
                }
                self.pos += i + 2;
                return Ok(Token::Open {
                    name,
                    attrs,
                    self_closing: true,
                });
            }
            if !saw_ws {
                return Err(SvgDiagnostic::err_element(
                    SvgDiagnosticKind::MalformedXml,
                    name,
                    format!("missing whitespace before attribute on <{name}>"),
                ));
            }
            let attr_start = i;
            while i < bytes.len()
                && !bytes[i].is_ascii_whitespace()
                && !matches!(bytes[i], b'=' | b'>' | b'/' | b'<' | b'"' | b'\'')
            {
                i += 1;
            }
            let attr_name = &rem[attr_start..i];
            if !is_xml_name(attr_name) {
                return Err(SvgDiagnostic::err_element(
                    SvgDiagnosticKind::MalformedXml,
                    name,
                    format!("invalid attribute name {attr_name:?} on <{name}>"),
                ));
            }
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if bytes.get(i) != Some(&b'=') {
                return Err(SvgDiagnostic::err_attr(
                    SvgDiagnosticKind::MalformedXml,
                    name,
                    attr_name,
                    format!("expected '=' after attribute {attr_name:?} on <{name}>"),
                ));
            }
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            let Some(&quote) = bytes.get(i).filter(|&&b| b == b'"' || b == b'\'') else {
                return Err(SvgDiagnostic::err_attr(
                    SvgDiagnosticKind::MalformedXml,
                    name,
                    attr_name,
                    format!("attribute {attr_name:?} on <{name}> must be quoted"),
                ));
            };
            i += 1;
            let val_start = i;
            while i < bytes.len() && bytes[i] != quote {
                if bytes[i] == b'<' {
                    return Err(SvgDiagnostic::err_attr(
                        SvgDiagnosticKind::MalformedXml,
                        name,
                        attr_name,
                        format!("unescaped '<' in attribute {attr_name:?} on <{name}>"),
                    ));
                }
                i += 1;
            }
            if i >= bytes.len() {
                return Err(SvgDiagnostic::err_attr(
                    SvgDiagnosticKind::MalformedXml,
                    name,
                    attr_name,
                    format!("unterminated attribute {attr_name:?} on <{name}>"),
                ));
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
                return Err(SvgDiagnostic::err_attr(
                    SvgDiagnosticKind::MalformedXml,
                    name,
                    attr_name,
                    format!("duplicate attribute {attr_name:?} on <{name}>"),
                ));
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
        return Err(SvgDiagnostic::err_new(
            SvgDiagnosticKind::DisallowedProlog,
            "XML processing instruction is not allowed",
        ));
    };
    if !after_xml
        .as_bytes()
        .first()
        .is_some_and(u8::is_ascii_whitespace)
    {
        return Err(SvgDiagnostic::err_new(
            SvgDiagnosticKind::DisallowedProlog,
            "XML processing instruction is not allowed",
        ));
    }
    let bytes = after_xml.as_bytes();
    let mut i = 0usize;
    let mut seen_version = false;
    let mut seen_encoding = false;
    let mut seen_standalone = false;
    loop {
        let ws_start = i;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        if i == ws_start {
            return Err(SvgDiagnostic::err_new(
                SvgDiagnosticKind::DisallowedProlog,
                "malformed XML declaration",
            ));
        }
        let start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && !matches!(bytes[i], b'=' | b'"' | b'\'' | b'<' | b'>' | b'?')
        {
            i += 1;
        }
        let key = &after_xml[start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if bytes.get(i) != Some(&b'=') {
            return Err(SvgDiagnostic::err_new(
                SvgDiagnosticKind::DisallowedProlog,
                "malformed XML declaration",
            ));
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let Some(&quote) = bytes.get(i).filter(|&&b| b == b'"' || b == b'\'') else {
            return Err(SvgDiagnostic::err_new(
                SvgDiagnosticKind::DisallowedProlog,
                "malformed XML declaration attribute",
            ));
        };
        i += 1;
        let val_start = i;
        while i < bytes.len() && bytes[i] != quote {
            i += 1;
        }
        if i >= bytes.len() {
            return Err(SvgDiagnostic::err_new(
                SvgDiagnosticKind::MalformedXml,
                "unterminated XML declaration attribute",
            ));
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
            _ => {
                return Err(SvgDiagnostic::err_new(
                    SvgDiagnosticKind::DisallowedProlog,
                    format!("disallowed XML declaration parameter {key:?}"),
                ));
            }
        }
    }
    if !seen_version {
        return Err(SvgDiagnostic::err_new(
            SvgDiagnosticKind::DisallowedProlog,
            "XML declaration missing version",
        ));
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

pub(super) fn validate_entities(raw: &str) -> SanitizeResult<()> {
    let mut rest = raw;
    while let Some(i) = rest.find('&') {
        let after = &rest[i + 1..];
        let Some(semi) = after.find(';') else {
            return Err(SvgDiagnostic::err_new(
                SvgDiagnosticKind::MalformedXml,
                "malformed XML entity",
            ));
        };
        let ent = &after[..semi];
        if !matches!(ent, "amp" | "lt" | "gt" | "quot" | "apos") {
            return Err(SvgDiagnostic::err_new(
                SvgDiagnosticKind::DisallowedEntity,
                format!("disallowed XML entity &{ent};"),
            ));
        }
        rest = &after[semi + 1..];
    }
    Ok(())
}

fn decode_entities(raw: &str) -> SanitizeResult<String> {
    if !raw.contains('&') {
        return Ok(raw.to_owned());
    }
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        let Some(semi) = after.find(';') else {
            return Err(SvgDiagnostic::err_new(
                SvgDiagnosticKind::MalformedXml,
                "malformed XML entity",
            ));
        };
        let ent = &after[..semi];
        match ent {
            "amp" => out.push('&'),
            "lt" => out.push('<'),
            "gt" => out.push('>'),
            "quot" => out.push('"'),
            "apos" => out.push('\''),
            _ => {
                return Err(SvgDiagnostic::err_new(
                    SvgDiagnosticKind::DisallowedEntity,
                    format!("disallowed XML entity &{ent};"),
                ));
            }
        }
        rest = &after[semi + 1..];
    }
    out.push_str(rest);
    Ok(out)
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
    for ch in val.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
}
