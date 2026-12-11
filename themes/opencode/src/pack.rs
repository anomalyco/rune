//! Shared validation and resource limits for runtime icon packs (`provider_icons` and `file_icons`).

use rune::Icon;
use serde_json::Value;

use crate::IconPackError;

pub(crate) const MAX_PACK_JSON_BYTES: usize = 2 * 1024 * 1024;
pub(crate) const MAX_NAME_BYTES: usize = 128;
pub(crate) const MAX_BODY_BYTES: usize = 64 * 1024;
pub(crate) const MAX_DYNAMIC_ICONS: usize = 1024;
pub(crate) const MAX_LEAKED_BYTES: usize = 2 * 1024 * 1024;
pub(crate) const MAX_DYNAMIC_MAPPINGS: usize = 2048;
pub(crate) const MAX_VIEW_BOX: f32 = 16_384.0;
pub(crate) const MAX_ALIAS_DEPTH: usize = 64;
const MAX_SVG_DEPTH: usize = 32;

pub(crate) fn check_pack_size(kind: &str, json: &str) -> Result<(), IconPackError> {
    if json.len() > MAX_PACK_JSON_BYTES {
        return Err(IconPackError::new(format!("{kind} icon pack JSON exceeds {MAX_PACK_JSON_BYTES} byte limit")));
    }
    Ok(())
}

pub(crate) fn validate_name(kind: &str, name: &str) -> Result<(), IconPackError> {
    if name.is_empty() {
        return Err(IconPackError::new(format!("{kind} must not be empty")));
    }
    if name.len() > MAX_NAME_BYTES {
        return Err(IconPackError::new(format!("{kind} exceeds {MAX_NAME_BYTES} byte limit")));
    }
    Ok(())
}

pub(crate) fn icon_leak_bytes(name_len: usize, body_len: usize) -> usize {
    name_len.saturating_add(body_len).saturating_add(std::mem::size_of::<Icon>())
}

pub(crate) fn alias_leak_bytes(name_len: usize) -> usize {
    name_len.saturating_add(std::mem::size_of::<Icon>())
}

pub(crate) fn parse_view(label: &str, value: Option<&Value>) -> Result<f32, IconPackError> {
    let Some(raw) = value.and_then(Value::as_f64) else {
        return Err(IconPackError::new(format!("icon {label:?} is missing numeric \"view\"")));
    };
    let view = raw as f32;
    if !view.is_finite() || view <= 0.0 || view > MAX_VIEW_BOX {
        return Err(IconPackError::new(format!("icon {label:?} has invalid \"view\": {raw}")));
    }
    Ok(view)
}

pub(crate) fn parse_body<'a>(label: &str, value: Option<&'a Value>) -> Result<&'a str, IconPackError> {
    let Some(body) = value.and_then(Value::as_str) else {
        return Err(IconPackError::new(format!("icon {label:?} is missing string \"body\"")));
    };
    if body.is_empty() {
        return Err(IconPackError::new(format!("icon {label:?} has empty \"body\"")));
    }
    if body.len() > MAX_BODY_BYTES {
        return Err(IconPackError::new(format!("icon {label:?} \"body\" exceeds {MAX_BODY_BYTES} byte limit")));
    }
    validate_svg_body(label, body)?;
    Ok(body)
}

/// Validates that `body` is a well-formed, balanced SVG fragment built only from allowed icon
/// tags, with valid SVG 2 path syntax on every `<path>` element and at least one geometry shape.
pub(crate) fn validate_svg_body(label: &str, body: &str) -> Result<(), IconPackError> {
    if body.is_empty() || body.len() > MAX_BODY_BYTES || body.as_bytes().contains(&0) {
        return Err(IconPackError::new(format!("icon {label:?} has invalid SVG body")));
    }
    let bytes = body.as_bytes();
    let n = bytes.len();
    let mut i = 0;
    let mut stack: Vec<&str> = Vec::new();
    let mut has_shape = false;

    while i < n {
        while i < n && is_xml_ws(bytes[i]) {
            i += 1;
        }
        if i >= n {
            break;
        }
        if bytes[i] != b'<' {
            return Err(IconPackError::new(format!("icon {label:?} contains unexpected text outside SVG tags")));
        }
        i += 1;
        if i >= n {
            return Err(IconPackError::new(format!("icon {label:?} has truncated SVG tag")));
        }
        if matches!(bytes[i], b'!' | b'?') {
            return Err(IconPackError::new(format!(
                "icon {label:?} contains disallowed SVG comment or processing instruction"
            )));
        }

        let is_close = bytes[i] == b'/';
        if is_close {
            i += 1;
        }
        let name_start = i;
        if i >= n || !bytes[i].is_ascii_alphabetic() {
            return Err(IconPackError::new(format!("icon {label:?} has invalid SVG tag name")));
        }
        while i < n && is_name_byte(bytes[i]) {
            i += 1;
        }
        let tag = &body[name_start..i];
        if !is_allowed_tag(tag) {
            return Err(IconPackError::new(format!("icon {label:?} uses disallowed SVG tag <{tag}>")));
        }

        if is_close {
            while i < n && is_xml_ws(bytes[i]) {
                i += 1;
            }
            if i >= n || bytes[i] != b'>' {
                return Err(IconPackError::new(format!("icon {label:?} has malformed closing tag </{tag}>")));
            }
            i += 1;
            if stack.pop() != Some(tag) {
                return Err(IconPackError::new(format!("icon {label:?} has mismatched closing tag </{tag}>")));
            }
            continue;
        }

        let mut self_close = false;
        let mut saw_path_d = false;
        loop {
            while i < n && is_xml_ws(bytes[i]) {
                i += 1;
            }
            if i >= n {
                return Err(IconPackError::new(format!("icon {label:?} has unclosed tag <{tag}>")));
            }
            if bytes[i] == b'>' {
                i += 1;
                break;
            }
            if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'>') {
                self_close = true;
                i += 2;
                break;
            }
            let attr_start = i;
            if !bytes[i].is_ascii_alphabetic() {
                return Err(IconPackError::new(format!("icon {label:?} has malformed attribute in <{tag}>")));
            }
            while i < n && is_name_byte(bytes[i]) {
                i += 1;
            }
            let attr_name = &body[attr_start..i];
            if attr_name.len() >= 2 && attr_name.as_bytes()[..2].eq_ignore_ascii_case(b"on") {
                return Err(IconPackError::new(format!("icon {label:?} uses disallowed attribute {attr_name:?}")));
            }
            while i < n && is_xml_ws(bytes[i]) {
                i += 1;
            }
            if i >= n || bytes[i] != b'=' {
                return Err(IconPackError::new(format!("icon {label:?} is missing '=' after attribute {attr_name:?}")));
            }
            i += 1;
            while i < n && is_xml_ws(bytes[i]) {
                i += 1;
            }
            if i >= n || !matches!(bytes[i], b'"' | b'\'') {
                return Err(IconPackError::new(format!("icon {label:?} has unquoted attribute {attr_name:?}")));
            }
            let quote = bytes[i];
            i += 1;
            let val_start = i;
            while i < n && bytes[i] != quote {
                i += 1;
            }
            if i >= n {
                return Err(IconPackError::new(format!(
                    "icon {label:?} has unclosed quote in attribute {attr_name:?}"
                )));
            }
            let val = &body[val_start..i];
            i += 1;

            if (attr_name.eq_ignore_ascii_case("href") || attr_name.eq_ignore_ascii_case("xlink:href"))
                && !val.trim().starts_with('#')
            {
                return Err(IconPackError::new(format!("icon {label:?} has non-local {attr_name:?} reference")));
            }
            if tag == "path" && attr_name == "d" {
                if !validate_svg_path(val) {
                    return Err(IconPackError::new(format!("icon {label:?} has invalid SVG path data")));
                }
                saw_path_d = true;
            }
        }

        if tag == "path" && !saw_path_d {
            return Err(IconPackError::new(format!("icon {label:?} has <path> without \"d\" attribute")));
        }
        if is_shape_tag(tag) {
            has_shape = true;
        }
        if !self_close {
            if stack.len() >= MAX_SVG_DEPTH {
                return Err(IconPackError::new(format!(
                    "icon {label:?} exceeds maximum SVG nesting depth ({MAX_SVG_DEPTH})"
                )));
            }
            stack.push(tag);
        }
    }

    if !stack.is_empty() {
        return Err(IconPackError::new(format!("icon {label:?} has unclosed SVG tags")));
    }
    if !has_shape {
        return Err(IconPackError::new(format!("icon {label:?} contains no SVG shape elements")));
    }
    Ok(())
}

fn is_xml_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r')
}

fn is_name_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b':' | b'_' | b'-')
}

fn is_allowed_tag(tag: &str) -> bool {
    matches!(
        tag,
        "path"
            | "rect"
            | "circle"
            | "ellipse"
            | "line"
            | "polygon"
            | "polyline"
            | "g"
            | "defs"
            | "clipPath"
            | "mask"
            | "linearGradient"
            | "radialGradient"
            | "stop"
            | "use"
    )
}

fn is_shape_tag(tag: &str) -> bool {
    matches!(tag, "path" | "rect" | "circle" | "ellipse" | "line" | "polygon" | "polyline" | "use")
}

/// Validates SVG 2 path data grammar matching `rune_core::shape::parse_svg_path`.
fn validate_svg_path(d: &str) -> bool {
    let mut p = PathLexer { s: d.as_bytes(), raw: d, i: 0 };
    let mut cmd = 0u8;
    let mut count = 0usize;
    p.skip_ws();
    while let Some(c) = p.peek() {
        if c.is_ascii_alphabetic() {
            if count == 0 && !matches!(c, b'M' | b'm') {
                return false;
            }
            cmd = c;
            p.i += 1;
            p.skip_ws();
        } else if !p.at_number() || matches!(cmd, 0 | b'Z' | b'z') {
            return false;
        }
        match cmd.to_ascii_uppercase() {
            b'M' => {
                if !p.pair() {
                    return false;
                }
                cmd = if cmd == b'm' { b'l' } else { b'L' };
            }
            b'Z' => {}
            b'L' | b'T' => {
                if !p.pair() {
                    return false;
                }
            }
            b'H' | b'V' => {
                if !p.number() {
                    return false;
                }
            }
            b'C' => {
                if !(p.pair() && p.pair() && p.pair()) {
                    return false;
                }
            }
            b'S' | b'Q' => {
                if !(p.pair() && p.pair()) {
                    return false;
                }
            }
            b'A' => {
                if !(p.number() && p.number() && p.number() && p.flag() && p.flag() && p.pair()) {
                    return false;
                }
            }
            _ => return false,
        }
        count += 1;
        p.skip_comma_ws();
    }
    count > 0
}

struct PathLexer<'a> {
    s: &'a [u8],
    raw: &'a str,
    i: usize,
}

impl PathLexer<'_> {
    fn peek(&self) -> Option<u8> {
        self.s.get(self.i).copied()
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r' | b'\x0c')) {
            self.i += 1;
        }
    }

    fn skip_comma_ws(&mut self) {
        self.skip_ws();
        if self.peek() == Some(b',') {
            self.i += 1;
            self.skip_ws();
        }
    }

    fn at_number(&self) -> bool {
        matches!(self.peek(), Some(b'0'..=b'9' | b'.' | b'-' | b'+'))
    }

    fn digits(&mut self) -> usize {
        let start = self.i;
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.i += 1;
        }
        self.i - start
    }

    fn number(&mut self) -> bool {
        let start = self.i;
        if matches!(self.peek(), Some(b'-' | b'+')) {
            self.i += 1;
        }
        let mut mantissa = self.digits();
        if self.peek() == Some(b'.') {
            self.i += 1;
            mantissa += self.digits();
        }
        if mantissa == 0 {
            self.i = start;
            return false;
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            let mark = self.i;
            self.i += 1;
            if matches!(self.peek(), Some(b'-' | b'+')) {
                self.i += 1;
            }
            if self.digits() == 0 {
                self.i = mark;
            }
        }
        let ok = self.raw[start..self.i].parse::<f32>().is_ok_and(f32::is_finite);
        self.skip_comma_ws();
        ok
    }

    fn flag(&mut self) -> bool {
        if !matches!(self.peek(), Some(b'0' | b'1')) {
            return false;
        }
        self.i += 1;
        self.skip_comma_ws();
        true
    }

    fn pair(&mut self) -> bool {
        self.number() && self.number()
    }
}
