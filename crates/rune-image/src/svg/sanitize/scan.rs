#![forbid(unsafe_code)]
//! Strict iterative XML prolog stripper, tag scanner, entity validator, and attribute escaper for
//! [`super::sanitize_svg`].

use super::{SvgDiagnostic, SvgDiagnosticKind};

pub(super) fn strip_comments_and_prolog(src: &str) -> Result<String, SvgDiagnostic> {
    let mut out = String::with_capacity(src.len());
    let mut rest = src.strip_prefix('\u{feff}').unwrap_or(src);
    let mut seen_xml_decl = false;
    let mut seen_comment = false;

    while let Some(i) = rest.find('<') {
        out.push_str(&rest[..i]);
        let after = &rest[i..];
        if let Some(comment) = after.strip_prefix("<!--") {
            let Some(end) = comment.find("-->") else {
                return Err(SvgDiagnostic::new(
                    SvgDiagnosticKind::MalformedXml,
                    "unterminated XML comment",
                ));
            };
            let body = &comment[..end];
            if body.contains("--") || body.ends_with('-') {
                return Err(SvgDiagnostic::new(
                    SvgDiagnosticKind::MalformedXml,
                    "XML comment contains disallowed '--'",
                ));
            }
            seen_comment = true;
            rest = &comment[end + 3..];
            continue;
        }
        if after.starts_with("<!") {
            return Err(SvgDiagnostic::new(
                SvgDiagnosticKind::DisallowedProlog,
                "XML DTD, entity declaration, or CDATA is not allowed",
            ));
        }
        if let Some(pi_rest) = after.strip_prefix("<?") {
            let Some(end) = pi_rest.find("?>") else {
                return Err(SvgDiagnostic::new(
                    SvgDiagnosticKind::MalformedXml,
                    "unterminated processing instruction",
                ));
            };
            let pi = &pi_rest[..end];
            if seen_xml_decl || seen_comment || !out.trim().is_empty() {
                return Err(SvgDiagnostic::new(
                    SvgDiagnosticKind::DisallowedProlog,
                    "XML processing instruction is not allowed",
                ));
            }
            validate_xml_decl(pi)?;
            seen_xml_decl = true;
            rest = &pi_rest[end + 2..];
            continue;
        }
        out.push('<');
        rest = &after[1..];
    }
    out.push_str(rest);
    Ok(out)
}

/// Validates a leading `<?xml ...?>` declaration body (`xml` followed by ASCII whitespace, then
/// `version` plus optional `encoding` and `standalone` pseudo-attributes). Rejects targets such as
/// `<?xml-stylesheet ...?>` whose prefix happens to start with `"xml"`.
fn validate_xml_decl(pi: &str) -> Result<(), SvgDiagnostic> {
    let Some(after_xml) = pi.strip_prefix("xml") else {
        return Err(SvgDiagnostic::new(
            SvgDiagnosticKind::DisallowedProlog,
            "XML processing instruction is not allowed",
        ));
    };
    if !after_xml
        .as_bytes()
        .first()
        .is_some_and(u8::is_ascii_whitespace)
    {
        return Err(SvgDiagnostic::new(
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
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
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
            return Err(SvgDiagnostic::new(
                SvgDiagnosticKind::DisallowedProlog,
                "malformed XML declaration",
            ));
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let Some(&quote) = bytes.get(i).filter(|&&b| b == b'"' || b == b'\'') else {
            return Err(SvgDiagnostic::new(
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
            return Err(SvgDiagnostic::new(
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
                return Err(SvgDiagnostic::new(
                    SvgDiagnosticKind::DisallowedProlog,
                    format!("disallowed XML declaration parameter {key:?}"),
                ));
            }
        }
    }
    if !seen_version {
        return Err(SvgDiagnostic::new(
            SvgDiagnosticKind::DisallowedProlog,
            "XML declaration missing version",
        ));
    }
    Ok(())
}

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
}

impl<'a> Scanner<'a> {
    pub(super) fn new(src: &'a str, max_attrs: usize) -> Self {
        Self {
            src,
            pos: 0,
            max_attrs,
        }
    }

    pub(super) fn next_token(&mut self) -> Result<Option<Token<'a>>, SvgDiagnostic> {
        if self.pos >= self.src.len() {
            return Ok(None);
        }
        let rem = &self.src[self.pos..];
        if !rem.starts_with('<') {
            let end = rem.find('<').unwrap_or(rem.len());
            self.pos += end;
            return Ok(Some(Token::Text(&rem[..end])));
        }
        if rem.starts_with("</") {
            let Some(close) = rem.find('>') else {
                return Err(SvgDiagnostic::new(
                    SvgDiagnosticKind::MalformedXml,
                    "unterminated closing tag",
                ));
            };
            let name = rem[2..close].trim();
            if !is_xml_name(name) {
                return Err(SvgDiagnostic::new(
                    SvgDiagnosticKind::MalformedXml,
                    format!("invalid closing tag name {name:?}"),
                ));
            }
            self.pos += close + 1;
            return Ok(Some(Token::Close(name)));
        }

        // Strict iterative opening-tag scan: stops attribute names on quotes/angle brackets so
        // malformed inputs like `<path a">b">` fail immediately without stalling.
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
            return Err(SvgDiagnostic::new(
                SvgDiagnosticKind::MalformedXml,
                format!("invalid opening tag name {name:?}"),
            ));
        }

        let mut attrs: Vec<(&'a str, String)> = Vec::new();
        loop {
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i >= bytes.len() {
                return Err(SvgDiagnostic::on_element(
                    SvgDiagnosticKind::MalformedXml,
                    name,
                    format!("unterminated opening tag <{name}>"),
                ));
            }
            if bytes[i] == b'>' {
                self.pos += i + 1;
                return Ok(Some(Token::Open {
                    name,
                    attrs,
                    self_closing: false,
                }));
            }
            if bytes[i] == b'/' {
                if bytes.get(i + 1) != Some(&b'>') {
                    return Err(SvgDiagnostic::on_element(
                        SvgDiagnosticKind::MalformedXml,
                        name,
                        format!("malformed self-closing tag <{name}/>"),
                    ));
                }
                self.pos += i + 2;
                return Ok(Some(Token::Open {
                    name,
                    attrs,
                    self_closing: true,
                }));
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
                return Err(SvgDiagnostic::on_element(
                    SvgDiagnosticKind::MalformedXml,
                    name,
                    format!("invalid attribute name {attr_name:?} on <{name}>"),
                ));
            }
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if bytes.get(i) != Some(&b'=') {
                return Err(SvgDiagnostic::on_attr(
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
                return Err(SvgDiagnostic::on_attr(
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
                    return Err(SvgDiagnostic::on_attr(
                        SvgDiagnosticKind::MalformedXml,
                        name,
                        attr_name,
                        format!("unescaped '<' in attribute {attr_name:?} on <{name}>"),
                    ));
                }
                i += 1;
            }
            if i >= bytes.len() {
                return Err(SvgDiagnostic::on_attr(
                    SvgDiagnosticKind::MalformedXml,
                    name,
                    attr_name,
                    format!("unterminated attribute {attr_name:?} on <{name}>"),
                ));
            }
            let raw_val = &rem[val_start..i];
            i += 1;
            if attrs.len() >= self.max_attrs {
                return Err(SvgDiagnostic::on_element(
                    SvgDiagnosticKind::LimitExceeded,
                    name,
                    format!("too many attributes on <{name}> (limit {})", self.max_attrs),
                ));
            }
            if attrs.iter().any(|(k, _)| *k == attr_name) {
                return Err(SvgDiagnostic::on_attr(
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

fn is_xml_name(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':' | '.'))
}

pub(super) fn validate_entities(raw: &str) -> Result<(), SvgDiagnostic> {
    let mut rest = raw;
    while let Some(i) = rest.find('&') {
        let after = &rest[i + 1..];
        let Some(semi) = after.find(';') else {
            return Err(SvgDiagnostic::new(
                SvgDiagnosticKind::MalformedXml,
                "malformed XML entity",
            ));
        };
        let ent = &after[..semi];
        if !matches!(ent, "amp" | "lt" | "gt" | "quot" | "apos") {
            return Err(SvgDiagnostic::new(
                SvgDiagnosticKind::DisallowedEntity,
                format!("disallowed XML entity &{ent};"),
            ));
        }
        rest = &after[semi + 1..];
    }
    Ok(())
}

fn decode_entities(raw: &str) -> Result<String, SvgDiagnostic> {
    if !raw.contains('&') {
        return Ok(raw.to_owned());
    }
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        let Some(semi) = after.find(';') else {
            return Err(SvgDiagnostic::new(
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
                return Err(SvgDiagnostic::new(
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
