//! Lightweight pure-Rust XML DOM parser and serializer used by Android manifest merging.

use crate::CliError;
use crate::args::error_fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct XmlElement {
    pub(crate) name: String,
    pub(crate) attrs: Vec<(String, String)>,
    pub(crate) children: Vec<XmlNode>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum XmlNode {
    Element(XmlElement),
    Text(String),
}

impl XmlElement {
    pub(crate) fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }

    pub(crate) fn set_attr_if_missing(&mut self, name: String, value: String) {
        if !self.attrs.iter().any(|(k, _)| k == &name) {
            self.attrs.push((name, value));
        }
    }

    pub(crate) fn child_elements(&self) -> impl Iterator<Item = &XmlElement> {
        self.children.iter().filter_map(|n| match n {
            XmlNode::Element(el) => Some(el),
            XmlNode::Text(_) => None,
        })
    }

    pub(crate) fn child_elements_mut(&mut self) -> impl Iterator<Item = &mut XmlElement> {
        self.children.iter_mut().filter_map(|n| match n {
            XmlNode::Element(el) => Some(el),
            XmlNode::Text(_) => None,
        })
    }
}

/// Maximum XML element nesting depth permitted by the manifest XML parser.
pub(crate) const MAX_XML_DEPTH: usize = 64;

pub(crate) fn parse_xml_document(raw: &str) -> Result<XmlElement, CliError> {
    let input = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let mut parser = XmlParser { input, pos: 0 };
    parser.skip_prolog()?;
    let root = parser.parse_element(0)?;
    parser.skip_prolog()?;
    if parser.pos < parser.input.len() {
        return Err(CliError::new(
            "unexpected trailing content after root XML element",
        ));
    }
    Ok(root)
}

pub(crate) fn serialize_xml_document(root: &XmlElement) -> String {
    let mut out = String::from("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n");
    write_xml_element(&mut out, root, 0);
    out
}

struct XmlParser<'a> {
    input: &'a str,
    pos: usize,
}

impl<'a> XmlParser<'a> {
    fn rest(&self) -> &'a str {
        &self.input[self.pos..]
    }

    fn skip_ws(&mut self) {
        while let Some(b) = self.rest().as_bytes().first() {
            if b.is_ascii_whitespace() {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn skip_prolog(&mut self) -> Result<(), CliError> {
        loop {
            self.skip_ws();
            let rest = self.rest();
            if rest.starts_with("<?") {
                let end = rest
                    .find("?>")
                    .ok_or_else(|| CliError::new("unterminated XML processing instruction"))?;
                self.pos += end + 2;
            } else if rest.starts_with("<!--") {
                let end = rest
                    .find("-->")
                    .ok_or_else(|| CliError::new("unterminated XML comment"))?;
                self.pos += end + 3;
            } else {
                break;
            }
        }
        Ok(())
    }

    fn parse_element(&mut self, depth: usize) -> Result<XmlElement, CliError> {
        if depth >= MAX_XML_DEPTH {
            return Err(error_fmt(format_args!(
                "XML element nesting exceeds maximum depth {MAX_XML_DEPTH}"
            )));
        }
        if !self.rest().starts_with('<') {
            return Err(CliError::new("expected `<` to start XML element"));
        }
        self.pos += 1;
        let name = self.parse_name()?;
        let mut attrs = Vec::new();
        loop {
            self.skip_ws();
            let rest = self.rest();
            if rest.starts_with("/>") {
                self.pos += 2;
                return Ok(XmlElement {
                    name,
                    attrs,
                    children: Vec::new(),
                });
            }
            if rest.starts_with('>') {
                self.pos += 1;
                break;
            }
            if rest.is_empty() {
                return Err(error_fmt(format_args!(
                    "unexpected EOF inside `<{name}>` opening tag"
                )));
            }
            let attr_name = self.parse_name()?;
            self.skip_ws();
            if !self.rest().starts_with('=') {
                return Err(error_fmt(format_args!(
                    "expected `=` after attribute `{attr_name}` in `<{name}>`"
                )));
            }
            self.pos += 1;
            self.skip_ws();
            let attr_val = self.parse_quoted_value(&attr_name)?;
            attrs.push((attr_name, attr_val));
        }

        let mut children = Vec::new();
        loop {
            let rest = self.rest();
            if rest.is_empty() {
                return Err(error_fmt(format_args!("unclosed XML element `<{name}>`")));
            }
            if rest.starts_with("<!--") {
                let end = rest
                    .find("-->")
                    .ok_or_else(|| CliError::new("unterminated XML comment"))?;
                self.pos += end + 3;
            } else if rest.starts_with("<![CDATA[") {
                let end = rest
                    .find("]]>")
                    .ok_or_else(|| CliError::new("unterminated CDATA section"))?;
                let cdata = &rest[9..end];
                if !cdata.is_empty() {
                    children.push(XmlNode::Text(cdata.to_string()));
                }
                self.pos += end + 3;
            } else if rest.starts_with("<?") {
                let end = rest
                    .find("?>")
                    .ok_or_else(|| CliError::new("unterminated XML processing instruction"))?;
                self.pos += end + 2;
            } else if rest.starts_with("</") {
                self.pos += 2;
                let close_name = self.parse_name()?;
                self.skip_ws();
                if !self.rest().starts_with('>') {
                    return Err(error_fmt(format_args!(
                        "expected `>` to close `</{close_name}>`"
                    )));
                }
                self.pos += 1;
                if close_name != name {
                    return Err(error_fmt(format_args!(
                        "mismatched XML closing tag: expected `</{name}>`, found `</{close_name}>`"
                    )));
                }
                break;
            } else if rest.starts_with('<') {
                children.push(XmlNode::Element(self.parse_element(depth + 1)?));
            } else {
                let next_lt = rest.find('<').unwrap_or(rest.len());
                let raw_text = &rest[..next_lt];
                self.pos += next_lt;
                let decoded = decode_xml_entities(raw_text);
                if !decoded.trim().is_empty() {
                    children.push(XmlNode::Text(decoded));
                }
            }
        }

        Ok(XmlElement {
            name,
            attrs,
            children,
        })
    }

    fn parse_name(&mut self) -> Result<String, CliError> {
        let rest = self.rest();
        let end = rest
            .find(|c: char| c.is_ascii_whitespace() || matches!(c, '>' | '/' | '=' | '<'))
            .unwrap_or(rest.len());
        if end == 0 {
            return Err(CliError::new("expected XML identifier"));
        }
        let name = &rest[..end];
        let mut chars = name.chars();
        let first = chars
            .next()
            .ok_or_else(|| CliError::new("expected XML identifier"))?;
        let valid_start = first.is_ascii_alphabetic()
            || first == '_'
            || (!first.is_ascii() && !first.is_whitespace());
        let valid_rest = chars.all(|c| {
            c.is_ascii_alphanumeric()
                || matches!(c, '_' | '-' | '.' | ':')
                || (!c.is_ascii() && !c.is_whitespace())
        });
        if !valid_start || !valid_rest {
            return Err(error_fmt(format_args!("invalid XML identifier `{name}`")));
        }
        let owned = name.to_string();
        self.pos += end;
        Ok(owned)
    }

    fn parse_quoted_value(&mut self, attr_name: &str) -> Result<String, CliError> {
        let rest = self.rest();
        let quote = rest.as_bytes().first().copied();
        if !matches!(quote, Some(b'"' | b'\'')) {
            return Err(error_fmt(format_args!(
                "expected quoted attribute value for `{attr_name}`"
            )));
        }
        let q = quote.unwrap() as char;
        self.pos += 1;
        let inner = self.rest();
        let end = inner.find(q).ok_or_else(|| {
            error_fmt(format_args!(
                "unterminated attribute value for `{attr_name}`"
            ))
        })?;
        let raw_val = &inner[..end];
        self.pos += end + 1;
        Ok(decode_xml_entities(raw_val))
    }
}

fn decode_xml_entities(raw: &str) -> String {
    if !raw.contains('&') {
        return raw.to_string();
    }
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        let Some(semi) = after.find(';') else {
            out.push('&');
            rest = after;
            continue;
        };
        let entity = &after[..semi];
        let decoded = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                u32::from_str_radix(&entity[2..], 16)
                    .ok()
                    .and_then(char::from_u32)
            }
            _ if entity.starts_with('#') => {
                entity[1..].parse::<u32>().ok().and_then(char::from_u32)
            }
            _ => None,
        };
        if let Some(ch) = decoded {
            out.push(ch);
        } else {
            out.push('&');
            out.push_str(entity);
            out.push(';');
        }
        rest = &after[semi + 1..];
    }
    out.push_str(rest);
    out
}

fn write_xml_element(out: &mut String, el: &XmlElement, depth: usize) {
    for _ in 0..depth {
        out.push_str("    ");
    }
    out.push('<');
    out.push_str(&el.name);
    for (k, v) in &el.attrs {
        out.push(' ');
        out.push_str(k);
        out.push_str("=\"");
        write_escaped_attr(out, v);
        out.push('"');
    }
    if el.children.is_empty() {
        out.push_str(" />\n");
        return;
    }
    out.push('>');
    let has_element_child = el.children.iter().any(|c| matches!(c, XmlNode::Element(_)));
    if has_element_child {
        out.push('\n');
    }
    for child in &el.children {
        match child {
            XmlNode::Element(sub) => write_xml_element(out, sub, depth + 1),
            XmlNode::Text(text) => write_escaped_text(out, text),
        }
    }
    if has_element_child {
        for _ in 0..depth {
            out.push_str("    ");
        }
    }
    out.push_str("</");
    out.push_str(&el.name);
    out.push_str(">\n");
}

fn write_escaped_attr(out: &mut String, raw: &str) {
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\n' => out.push_str("&#10;"),
            '\r' => out.push_str("&#13;"),
            '\t' => out.push_str("&#9;"),
            _ => out.push(ch),
        }
    }
}

fn write_escaped_text(out: &mut String, raw: &str) {
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
}
