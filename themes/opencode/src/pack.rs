//! Shared validation and resource limits for runtime icon packs (`provider_icons` and `file_icons`).

use std::borrow::Cow;

use rune::Icon;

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

const MAX_JSON_DEPTH: usize = 128;

pub(crate) fn validate_view(label: &str, raw: f64) -> Result<f32, IconPackError> {
    let view = raw as f32;
    if !view.is_finite() || view <= 0.0 || view > MAX_VIEW_BOX {
        return Err(IconPackError::new(format!("icon {label:?} has invalid \"view\": {raw}")));
    }
    Ok(view)
}

pub(crate) fn validate_body(label: &str, body: &str) -> Result<(), IconPackError> {
    if body.is_empty() {
        return Err(IconPackError::new(format!("icon {label:?} has empty \"body\"")));
    }
    if body.len() > MAX_BODY_BYTES {
        return Err(IconPackError::new(format!("icon {label:?} \"body\" exceeds {MAX_BODY_BYTES} byte limit")));
    }
    validate_svg_body(label, body)
}

/// Zero-DOM streaming RFC 8259 JSON scanner that deserializes icon packs directly into compact
/// validated structs without allocating an intermediate `rune_json::Value` tree.
pub(crate) struct JsonScanner<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
    kind: &'static str,
}

impl<'a> JsonScanner<'a> {
    pub(crate) fn new(kind: &'static str, src: &'a str) -> Self {
        Self { src, bytes: src.as_bytes(), pos: 0, kind }
    }

    fn syntax_err(&self, msg: &str) -> IconPackError {
        IconPackError::new(format!("invalid {} icon pack JSON at byte {}: {msg}", self.kind, self.pos))
    }

    pub(crate) fn skip_ws(&mut self) {
        while let Some(&b) = self.bytes.get(self.pos) {
            if matches!(b, b' ' | b'\t' | b'\n' | b'\r') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    pub(crate) fn peek(&mut self) -> Option<u8> {
        self.skip_ws();
        self.bytes.get(self.pos).copied()
    }

    pub(crate) fn expect_byte(&mut self, expected: u8) -> Result<(), IconPackError> {
        self.skip_ws();
        if self.bytes.get(self.pos) == Some(&expected) {
            self.pos += 1;
            Ok(())
        } else {
            Err(self.syntax_err(&format!("expected '{}'", expected as char)))
        }
    }

    pub(crate) fn finish(&mut self) -> Result<(), IconPackError> {
        self.skip_ws();
        if self.pos != self.bytes.len() {
            return Err(self.syntax_err("trailing characters after JSON root"));
        }
        Ok(())
    }

    /// Streams key/value entries of a JSON object without building an intermediate map.
    pub(crate) fn parse_object<F>(&mut self, mut on_entry: F) -> Result<(), IconPackError>
    where
        F: FnMut(&mut Self, Cow<'a, str>) -> Result<(), IconPackError>,
    {
        self.expect_byte(b'{')?;
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(());
        }
        loop {
            let key = self.parse_string()?;
            self.expect_byte(b':')?;
            on_entry(self, key)?;
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                }
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(());
                }
                _ => return Err(self.syntax_err("expected ',' or '}' in object")),
            }
        }
    }

    /// Streams elements of a JSON array without allocating an intermediate `Vec<Value>`.
    pub(crate) fn parse_array<F>(&mut self, mut on_elem: F) -> Result<(), IconPackError>
    where
        F: FnMut(&mut Self, usize) -> Result<(), IconPackError>,
    {
        self.expect_byte(b'[')?;
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(());
        }
        let mut idx = 0usize;
        loop {
            on_elem(self, idx)?;
            idx += 1;
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                }
                Some(b']') => {
                    self.pos += 1;
                    return Ok(());
                }
                _ => return Err(self.syntax_err("expected ',' or ']' in array")),
            }
        }
    }

    /// Parses a JSON string, borrowing directly from the input slice when it has no escapes.
    pub(crate) fn parse_string(&mut self) -> Result<Cow<'a, str>, IconPackError> {
        self.skip_ws();
        if self.bytes.get(self.pos) != Some(&b'"') {
            return Err(self.syntax_err("expected string"));
        }
        self.pos += 1;
        let start = self.pos;
        while let Some(&b) = self.bytes.get(self.pos) {
            if b == b'"' {
                let s = &self.src[start..self.pos];
                self.pos += 1;
                return Ok(Cow::Borrowed(s));
            }
            if b == b'\\' {
                break;
            }
            if b < 0x20 {
                return Err(self.syntax_err("unescaped control character in string"));
            }
            self.pos += 1;
        }
        if self.pos >= self.bytes.len() {
            return Err(self.syntax_err("unterminated string"));
        }
        let mut out = String::with_capacity(self.pos.saturating_sub(start).saturating_add(32));
        out.push_str(&self.src[start..self.pos]);
        loop {
            let Some(&b) = self.bytes.get(self.pos) else {
                return Err(self.syntax_err("unterminated string"));
            };
            if b == b'"' {
                self.pos += 1;
                return Ok(Cow::Owned(out));
            }
            if b == b'\\' {
                self.pos += 1;
                let Some(&esc) = self.bytes.get(self.pos) else {
                    return Err(self.syntax_err("truncated string escape"));
                };
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\u{0008}'),
                    b'f' => out.push('\u{000C}'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let code = self.parse_hex4()?;
                        if (0xD800..=0xDBFF).contains(&code) {
                            if self.bytes.get(self.pos) != Some(&b'\\')
                                || self.bytes.get(self.pos + 1) != Some(&b'u')
                            {
                                return Err(self.syntax_err("unpaired UTF-16 high surrogate"));
                            }
                            self.pos += 2;
                            let low = self.parse_hex4()?;
                            if !(0xDC00..=0xDFFF).contains(&low) {
                                return Err(self.syntax_err("invalid UTF-16 low surrogate"));
                            }
                            let combined =
                                0x1_0000 + (((u32::from(code) - 0xD800) << 10) | (u32::from(low) - 0xDC00));
                            let ch = char::from_u32(combined)
                                .ok_or_else(|| self.syntax_err("invalid surrogate scalar"))?;
                            out.push(ch);
                        } else if (0xDC00..=0xDFFF).contains(&code) {
                            return Err(self.syntax_err("unpaired UTF-16 low surrogate"));
                        } else {
                            let ch = char::from_u32(u32::from(code))
                                .ok_or_else(|| self.syntax_err("invalid unicode escape"))?;
                            out.push(ch);
                        }
                    }
                    _ => return Err(self.syntax_err("invalid escape sequence")),
                }
                continue;
            }
            if b < 0x20 {
                return Err(self.syntax_err("unescaped control character in string"));
            }
            let chunk_start = self.pos;
            while let Some(&c) = self.bytes.get(self.pos) {
                if c == b'"' || c == b'\\' || c < 0x20 {
                    break;
                }
                self.pos += 1;
            }
            out.push_str(&self.src[chunk_start..self.pos]);
        }
    }

    fn parse_hex4(&mut self) -> Result<u16, IconPackError> {
        let mut val = 0u16;
        for _ in 0..4 {
            let Some(&b) = self.bytes.get(self.pos) else {
                return Err(self.syntax_err("truncated unicode escape"));
            };
            let digit = match b {
                b'0'..=b'9' => u16::from(b - b'0'),
                b'a'..=b'f' => u16::from(b - b'a' + 10),
                b'A'..=b'F' => u16::from(b - b'A' + 10),
                _ => return Err(self.syntax_err("invalid hex digit in unicode escape")),
            };
            val = (val << 4) | digit;
            self.pos += 1;
        }
        Ok(val)
    }

    /// Parses an RFC 8259 JSON number into `f64`.
    pub(crate) fn parse_f64(&mut self) -> Result<f64, IconPackError> {
        self.skip_ws();
        let start = self.pos;
        if self.bytes.get(self.pos) == Some(&b'-') {
            self.pos += 1;
        }
        match self.bytes.get(self.pos).copied() {
            Some(b'0') => {
                self.pos += 1;
            }
            Some(b'1'..=b'9') => {
                self.pos += 1;
                while matches!(self.bytes.get(self.pos), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            _ => return Err(self.syntax_err("expected number")),
        }
        if self.bytes.get(self.pos) == Some(&b'.') {
            self.pos += 1;
            let frac_start = self.pos;
            while matches!(self.bytes.get(self.pos), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
            if self.pos == frac_start {
                return Err(self.syntax_err("expected fractional digit"));
            }
        }
        if matches!(self.bytes.get(self.pos), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.bytes.get(self.pos), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            let exp_start = self.pos;
            while matches!(self.bytes.get(self.pos), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
            if self.pos == exp_start {
                return Err(self.syntax_err("expected exponent digit"));
            }
        }
        let raw = &self.src[start..self.pos];
        let num = raw.parse::<f64>().map_err(|_| self.syntax_err("number out of f64 range"))?;
        if !num.is_finite() {
            return Err(self.syntax_err("non-finite JSON number"));
        }
        Ok(num)
    }

    /// Skips any valid JSON value while enforcing a strict nesting depth cap.
    pub(crate) fn skip_value(&mut self) -> Result<(), IconPackError> {
        self.skip_value_depth(0)
    }

    fn skip_value_depth(&mut self, depth: usize) -> Result<(), IconPackError> {
        if depth >= MAX_JSON_DEPTH {
            return Err(self.syntax_err("exceeds maximum JSON nesting depth"));
        }
        match self.peek() {
            Some(b'"') => {
                let _ = self.parse_string()?;
                Ok(())
            }
            Some(b'-' | b'0'..=b'9') => {
                let _ = self.parse_f64()?;
                Ok(())
            }
            Some(b't') => self.expect_literal(b"true"),
            Some(b'f') => self.expect_literal(b"false"),
            Some(b'n') => self.expect_literal(b"null"),
            Some(b'{') => self.parse_object(|s, _k| s.skip_value_depth(depth + 1)),
            Some(b'[') => self.parse_array(|s, _| s.skip_value_depth(depth + 1)),
            _ => Err(self.syntax_err("unexpected token")),
        }
    }

    fn expect_literal(&mut self, lit: &[u8]) -> Result<(), IconPackError> {
        if self.bytes.get(self.pos..self.pos + lit.len()) == Some(lit) {
            self.pos += lit.len();
            Ok(())
        } else {
            Err(self.syntax_err("invalid JSON literal"))
        }
    }

    /// Streams a `{"view": <number>, "body": "<svg>"}` object directly, validating `view` and
    /// `body` without building any intermediate `rune_json::Value` object.
    pub(crate) fn parse_icon_spec(&mut self, label: &str) -> Result<(f32, Cow<'a, str>), IconPackError> {
        let mut view: Option<f32> = None;
        let mut body: Option<Cow<'a, str>> = None;
        self.parse_object(|s, field| match field.as_ref() {
            "view" => {
                if !matches!(s.peek(), Some(b'-' | b'0'..=b'9')) {
                    return Err(IconPackError::new(format!("icon {label:?} is missing numeric \"view\"")));
                }
                let raw = s.parse_f64()?;
                view = Some(validate_view(label, raw)?);
                Ok(())
            }
            "body" => {
                if s.peek() != Some(b'"') {
                    return Err(IconPackError::new(format!("icon {label:?} is missing string \"body\"")));
                }
                let parsed = s.parse_string()?;
                validate_body(label, &parsed)?;
                body = Some(parsed);
                Ok(())
            }
            _ => s.skip_value(),
        })?;
        let Some(view) = view else {
            return Err(IconPackError::new(format!("icon {label:?} is missing numeric \"view\"")));
        };
        let Some(body) = body else {
            return Err(IconPackError::new(format!("icon {label:?} is missing string \"body\"")));
        };
        Ok((view, body))
    }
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
