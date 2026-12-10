#![forbid(unsafe_code)]

//! Fixed-point HTML snapshot sanitization, inline `<style>` escaping, and SVG still validation.

use std::borrow::Cow;

const MAX_SANITIZE_PASSES: usize = 16;

/// Paired container tags whose entire subtree (and any unclosed tail) is stripped.
const STRIP_CONTAINER_TAGS: &[&[u8]] = &[
    b"script",
    b"style",
    b"iframe",
    b"object",
    b"applet",
    b"template",
    b"foreignobject",
    b"noscript",
    b"handler",
    b"listener",
    b"animate",
    b"animatemotion",
    b"animatetransform",
    b"set",
];

/// Standalone / void dangerous tags stripped whenever encountered.
const STRIP_VOID_TAGS: &[&[u8]] = &[b"embed", b"meta", b"base", b"link", b"use"];

/// Strips `<script ...>...</script>` blocks (case-insensitive) to a fixed point.
pub fn strip_script_tags(html: &str) -> String {
    let mut current = html.replace('\0', "");
    for _ in 0..MAX_SANITIZE_PASSES {
        let next = strip_single_container_pass(&current, b"script");
        if next == current {
            return next;
        }
        current = next;
    }
    current.replace('<', "&lt;")
}

/// Sanitizes an untrusted HTML snapshot fragment to a fixed point.
///
/// Strips active/embedded elements (`<script>`, `<style>`, `<meta>`, `<base>`, `<link>`,
/// `<iframe>`, `<object>`, `<embed>`, `<applet>`, `<template>`, `<foreignobject>`, `<noscript>`,
/// SVG animation/use/handler elements), HTML comments, all `on*=` event handler attributes,
/// `srcdoc` / `formaction`, and `javascript:` / `vbscript:` / `data:` URLs (including
/// entity-encoded / whitespace-obfuscated variants). Preserves harmless inline `style="..."`
/// declarations (such as rich-text and syntax-highlighting colors) after filtering dangerous CSS
/// primitives (`expression(`, `url(`, `@import`, `javascript:`, `vbscript:`, `-moz-binding`,
/// `behavior:`).
pub fn sanitize_html_fragment(raw: &str) -> String {
    let mut current = raw.replace('\0', "");
    for _ in 0..MAX_SANITIZE_PASSES {
        let next = sanitize_pass(&current);
        if next == current {
            return next;
        }
        current = next;
    }
    // Fail closed if adversarial nesting did not converge within MAX_SANITIZE_PASSES.
    current.replace('<', "&lt;")
}

/// Escapes CSS text embedded inside an inline `<style>` element so `</style` (any ASCII case)
/// can never terminate the style block early.
pub fn escape_style_text(css: &str) -> String {
    let clean: Cow<'_, str> = if css.contains('\0') {
        Cow::Owned(css.replace('\0', ""))
    } else {
        Cow::Borrowed(css)
    };
    let bytes = clean.as_bytes();
    let mut out = String::with_capacity(clean.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'<'
            && bytes.get(i + 1) == Some(&b'/')
            && bytes
                .get(i + 2..i + 7)
                .is_some_and(|s| s.eq_ignore_ascii_case(b"style"))
        {
            out.push_str("<\\/");
            i += 2;
        } else if let Some(ch) = clean[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

/// Rejects SVG stills that are invalid UTF-8 or contain DTDs/entities, active elements, `on*=`
/// event handlers, or dangerous URL schemes (`javascript:`, `vbscript:`, `data:`).
pub fn validate_svg_still(bytes: &[u8]) -> Result<(), String> {
    let text =
        std::str::from_utf8(bytes).map_err(|e| format!("SVG still must be valid UTF-8: {e}"))?;
    if text.contains('\0') {
        return Err("SVG still must not contain NUL bytes".to_owned());
    }
    if contains_xml_decl_ci(text.as_bytes()) {
        return Err("SVG still must not contain DOCTYPE or ENTITY declarations".to_owned());
    }
    let raw_bytes = text.as_bytes();
    let mut i = 0;
    while i < raw_bytes.len() {
        if raw_bytes[i] != b'<' {
            i += 1;
            continue;
        }
        if text[i..].starts_with("<!--") {
            let Some(end) = text[i + 4..].find("-->") else {
                return Err("SVG still contains an unclosed HTML/XML comment".to_owned());
            };
            i += 4 + end + 3;
            continue;
        }
        if raw_bytes.get(i + 1) == Some(&b'?') {
            let is_leading_xml_decl = text[..i].trim_start_matches('\u{feff}').trim().is_empty()
                && raw_bytes
                    .get(i + 2..i + 5)
                    .is_some_and(|s| s.eq_ignore_ascii_case(b"xml"))
                && raw_bytes.get(i + 5).is_some_and(u8::is_ascii_whitespace);
            if !is_leading_xml_decl {
                return Err("SVG still contains a disallowed XML processing instruction".to_owned());
            }
            let Some(end_rel) = text[i + 2..].find("?>") else {
                return Err("SVG still contains an unclosed XML declaration".to_owned());
            };
            i += 2 + end_rel + 2;
            continue;
        }
        if raw_bytes.get(i + 1) == Some(&b'!') {
            let Some(end) = find_tag_end(raw_bytes, i + 1) else {
                return Err("SVG still contains an unclosed XML declaration".to_owned());
            };
            i = end + 1;
            continue;
        }
        let closing = raw_bytes.get(i + 1) == Some(&b'/');
        let name_start = if closing { i + 2 } else { i + 1 };
        let name_end = scan_tag_name_end(raw_bytes, name_start);
        if name_end > name_start {
            let tag = &raw_bytes[name_start..name_end];
            if is_disallowed_tag(tag) {
                let tag_name = String::from_utf8_lossy(tag);
                return Err(format!(
                    "SVG still contains disallowed element <{tag_name}>"
                ));
            }
            let tag_end_opt = if closing {
                find_closing_tag_delim(raw_bytes, name_end)
            } else {
                find_tag_end_stop_at_lt(raw_bytes, name_end)
            };
            let Some(tag_end) = tag_end_opt else {
                return Err("SVG still contains a malformed or unclosed tag".to_owned());
            };
            if raw_bytes[tag_end] != b'>' {
                return Err("SVG still contains nested `<` inside a tag".to_owned());
            }
            if !closing {
                let attr_slice = &text[name_end..tag_end];
                if let Some(reason) = find_unsafe_attr(attr_slice) {
                    return Err(format!("SVG still rejected: {reason}"));
                }
            }
            i = tag_end + 1;
        } else {
            i += 1;
        }
    }
    Ok(())
}

fn strip_single_container_pass(html: &str, tag: &[u8]) -> String {
    let bytes = html.as_bytes();
    let mut out = String::with_capacity(html.len());
    let mut cursor = 0;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'<' {
            let closing = bytes.get(i + 1) == Some(&b'/');
            let name_start = if closing { i + 2 } else { i + 1 };
            let name_end = scan_tag_name_end(bytes, name_start);
            if name_end > name_start
                && local_tag_name(&bytes[name_start..name_end]).eq_ignore_ascii_case(tag)
            {
                out.push_str(&html[cursor..i]);
                if closing {
                    let next = find_closing_tag_delim(bytes, name_end).map_or(bytes.len(), |end| {
                        if bytes[end] == b'>' { end + 1 } else { end }
                    });
                    cursor = next;
                    i = next;
                } else {
                    let search_from =
                        find_tag_end_stop_at_lt(bytes, name_end).map_or(bytes.len(), |end| {
                            if bytes[end] == b'>' { end + 1 } else { end }
                        });
                    if let Some(close_end) = find_closing_tag_end_ci(bytes, search_from, tag) {
                        cursor = close_end;
                        i = close_end;
                    } else {
                        cursor = bytes.len();
                        break;
                    }
                }
                continue;
            }
        }
        i += 1;
    }
    if cursor < html.len() {
        out.push_str(&html[cursor..]);
    }
    out
}

fn sanitize_pass(html: &str) -> String {
    let bytes = html.as_bytes();
    let mut out = String::with_capacity(html.len());
    let mut cursor = 0;
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        if html[i..].starts_with("<!--") {
            out.push_str(&html[cursor..i]);
            if let Some(end) = html[i + 4..].find("-->") {
                cursor = i + 4 + end + 3;
                i = cursor;
            } else {
                cursor = bytes.len();
                break;
            }
            continue;
        }
        let closing = bytes.get(i + 1) == Some(&b'/');
        let name_start = if closing { i + 2 } else { i + 1 };
        let name_end = scan_tag_name_end(bytes, name_start);
        if name_end == name_start {
            i += 1;
            continue;
        }
        let tag = &bytes[name_start..name_end];
        if !closing && let Some(container) = find_container_tag(tag) {
            out.push_str(&html[cursor..i]);
            let search_from = find_tag_end_stop_at_lt(bytes, name_end).map_or(bytes.len(), |end| {
                if bytes[end] == b'>' { end + 1 } else { end }
            });
            if let Some(close_end) = find_closing_tag_end_ci(bytes, search_from, container) {
                cursor = close_end;
                i = close_end;
            } else {
                cursor = bytes.len();
                break;
            }
            continue;
        }
        if is_disallowed_tag(tag) {
            out.push_str(&html[cursor..i]);
            let next = find_tag_end_stop_at_lt(bytes, name_end).map_or(bytes.len(), |end| {
                if bytes[end] == b'>' { end + 1 } else { end }
            });
            cursor = next;
            i = next;
            continue;
        }
        let tag_end_opt = if closing {
            find_closing_tag_delim(bytes, name_end)
        } else {
            find_tag_end_stop_at_lt(bytes, name_end)
        };
        let Some(tag_end) = tag_end_opt else {
            // Unfinished tag reaching EOF: escape `<` so truncated markup stays inert text.
            out.push_str(&html[cursor..i]);
            out.push_str("&lt;");
            cursor = i + 1;
            i += 1;
            continue;
        };
        if bytes[tag_end] == b'<' {
            // Truncated tag interrupted by another `<` (for example `<img onerror=x <b>` or
            // `<scr<script></script>ipt>`): escape the outer `<` as `&lt;` and continue
            // scanning so nested tags are still sanitized and never leave raw attributes active.
            out.push_str(&html[cursor..i]);
            out.push_str("&lt;");
            cursor = i + 1;
            i += 1;
            continue;
        }
        out.push_str(&html[cursor..i]);
        let tag_str = &html[name_start..name_end];
        if closing {
            // Always emit canonical `</name>`, stripping any trailing junk/quotes/attributes.
            out.push_str("</");
            out.push_str(tag_str);
            out.push('>');
        } else {
            let attr_slice = &html[name_end..tag_end];
            write_sanitized_open_tag(&mut out, tag_str, attr_slice);
        }
        cursor = tag_end + 1;
        i = tag_end + 1;
    }

    if cursor < html.len() {
        out.push_str(&html[cursor..]);
    }
    out
}

/// Returns the local XML/HTML tag name after any namespace prefix (e.g. `svg:script` -> `script`).
fn local_tag_name(tag: &[u8]) -> &[u8] {
    tag.rsplit(|&b| b == b':').next().unwrap_or(tag)
}

fn find_container_tag(tag: &[u8]) -> Option<&'static [u8]> {
    let local = local_tag_name(tag);
    STRIP_CONTAINER_TAGS
        .iter()
        .copied()
        .find(|cand| local.eq_ignore_ascii_case(cand))
}

fn is_disallowed_tag(tag: &[u8]) -> bool {
    let local = local_tag_name(tag);
    find_container_tag(local).is_some()
        || STRIP_VOID_TAGS
            .iter()
            .any(|cand| local.eq_ignore_ascii_case(cand))
}

fn contains_xml_decl_ci(bytes: &[u8]) -> bool {
    let mut i = 0;
    while let Some(rel) = bytes[i..].iter().position(|&b| b == b'<') {
        let pos = i + rel;
        if bytes.get(pos + 1) == Some(&b'!') {
            let rest = &bytes[pos + 2..];
            if rest
                .get(..7)
                .is_some_and(|s| s.eq_ignore_ascii_case(b"doctype"))
                || rest
                    .get(..6)
                    .is_some_and(|s| s.eq_ignore_ascii_case(b"entity"))
            {
                return true;
            }
        }
        i = pos + 1;
    }
    false
}

fn starts_with_on_ci(name: &str) -> bool {
    name.as_bytes()
        .get(..2)
        .is_some_and(|b| b.eq_ignore_ascii_case(b"on"))
}

fn is_disallowed_attr(name: &str) -> bool {
    name.eq_ignore_ascii_case("srcdoc") || name.eq_ignore_ascii_case("formaction")
}

fn find_unsafe_attr(attr_slice: &str) -> Option<String> {
    let (attrs, _) = parse_attrs(attr_slice);
    for (name, value) in attrs {
        if starts_with_on_ci(name) {
            return Some(format!("disallowed event attribute '{name}'"));
        }
        if is_disallowed_attr(name) {
            return Some(format!("disallowed attribute '{name}'"));
        }
        if is_url_attr(name)
            && let Some(val) = value
            && is_dangerous_url(val)
        {
            return Some(format!("disallowed URL scheme in '{name}'"));
        }
        if name.eq_ignore_ascii_case("style")
            && let Some(val) = value
            && has_dangerous_css(val)
        {
            return Some("disallowed CSS construct in 'style'".to_owned());
        }
    }
    None
}

fn write_sanitized_open_tag(out: &mut String, tag: &str, attr_slice: &str) {
    let (attrs, self_closing) = parse_attrs(attr_slice);
    out.push('<');
    out.push_str(tag);
    for (name, value) in attrs {
        if starts_with_on_ci(name) || is_disallowed_attr(name) {
            continue;
        }
        if is_url_attr(name)
            && let Some(val) = value
            && is_dangerous_url(val)
        {
            continue;
        }
        if name.eq_ignore_ascii_case("style") {
            if let Some(val) = value {
                let cleaned = sanitize_inline_style(val);
                if !cleaned.is_empty() {
                    out.push(' ');
                    out.push_str(name);
                    out.push_str("=\"");
                    push_idempotent_attr_val(out, &cleaned);
                    out.push('"');
                }
            }
            continue;
        }
        out.push(' ');
        out.push_str(name);
        if let Some(val) = value {
            out.push_str("=\"");
            push_idempotent_attr_val(out, val);
            out.push('"');
        }
    }
    if self_closing {
        out.push_str(" /");
    }
    out.push('>');
}

fn parse_attrs(slice: &str) -> (Vec<(&str, Option<&str>)>, bool) {
    let bytes = slice.as_bytes();
    let mut i = 0;
    let mut attrs = Vec::new();
    let mut self_closing = false;

    while i < bytes.len() {
        let iter_start = i;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        if bytes[i] == b'/' {
            self_closing = true;
            i += 1;
            continue;
        }
        let name_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && !matches!(bytes[i], b'=' | b'/' | b'>')
        {
            i += 1;
        }
        let name = &slice[name_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let value = if i < bytes.len() && bytes[i] == b'=' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i >= bytes.len() {
                Some("")
            } else if bytes[i] == b'"' || bytes[i] == b'\'' {
                let quote = bytes[i];
                i += 1;
                let v_start = i;
                while i < bytes.len() && bytes[i] != quote {
                    i += 1;
                }
                let val = &slice[v_start..i];
                if i < bytes.len() {
                    i += 1;
                }
                Some(val)
            } else {
                let v_start = i;
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' {
                    if bytes[i] == b'/' && i + 1 == bytes.len() {
                        break;
                    }
                    i += 1;
                }
                Some(&slice[v_start..i])
            }
        } else {
            None
        };
        if !name.is_empty()
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b':'))
        {
            attrs.push((name, value));
        }
        // Guarantee strict forward progress on malformed input (for example stray `>` bytes).
        if i == iter_start {
            i += slice[i..].chars().next().map_or(1, char::len_utf8);
        }
    }
    (attrs, self_closing)
}

fn push_idempotent_attr_val(out: &mut String, val: &str) {
    for ch in val.chars() {
        match ch {
            '"' => out.push_str("&quot;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\0' => {}
            other => out.push(other),
        }
    }
}

fn is_url_attr(name: &str) -> bool {
    const URL_ATTRS: [&str; 8] = [
        "href",
        "src",
        "xlink:href",
        "action",
        "poster",
        "background",
        "data",
        "cite",
    ];
    URL_ATTRS.iter().any(|cand| name.eq_ignore_ascii_case(cand))
}

fn is_dangerous_url(raw: &str) -> bool {
    let decoded = decode_entities_for_scheme(raw);
    let mut prefix = [0u8; 11];
    let mut len = 0;
    for c in decoded.chars() {
        if c.is_control() || c.is_ascii_whitespace() {
            continue;
        }
        if !c.is_ascii() {
            break;
        }
        prefix[len] = (c as u8).to_ascii_lowercase();
        len += 1;
        if len == prefix.len() {
            break;
        }
    }
    let p = &prefix[..len];
    p.starts_with(b"javascript:") || p.starts_with(b"vbscript:") || p.starts_with(b"data:")
}

fn decode_entities_for_scheme(raw: &str) -> Cow<'_, str> {
    if !raw.contains('&') {
        return Cow::Borrowed(raw);
    }
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'&'
            && let Some((ch, consumed)) = decode_entity_at(&raw[i + 1..])
        {
            out.push(ch);
            i += 1 + consumed;
            continue;
        }
        if let Some(ch) = raw[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    Cow::Owned(out)
}

fn decode_entity_at(after_amp: &str) -> Option<(char, usize)> {
    if let Some(semi_rel) = after_amp.find(';')
        && semi_rel <= 12
        && let Some(ch) = decode_one_entity(&after_amp[..semi_rel])
    {
        return Some((ch, semi_rel + 1));
    }
    // Also handle semicolon-less numeric HTML5 character references (e.g. `&#106avascript:`).
    if let Some(rest) = after_amp
        .strip_prefix("#x")
        .or_else(|| after_amp.strip_prefix("#X"))
    {
        let len = rest
            .bytes()
            .take(8)
            .take_while(u8::is_ascii_hexdigit)
            .count();
        if len > 0
            && let Ok(code) = u32::from_str_radix(&rest[..len], 16)
            && let Some(ch) = char::from_u32(code)
        {
            return Some((ch, 2 + len));
        }
    } else if let Some(rest) = after_amp.strip_prefix('#') {
        let len = rest.bytes().take(8).take_while(u8::is_ascii_digit).count();
        if len > 0
            && let Ok(code) = rest[..len].parse::<u32>()
            && let Some(ch) = char::from_u32(code)
        {
            return Some((ch, 1 + len));
        }
    }
    None
}

fn decode_one_entity(body: &str) -> Option<char> {
    if let Some(hex) = body.strip_prefix("#x").or_else(|| body.strip_prefix("#X")) {
        let code = u32::from_str_radix(hex, 16).ok()?;
        return char::from_u32(code);
    }
    if let Some(dec) = body.strip_prefix('#') {
        let code = dec.parse::<u32>().ok()?;
        return char::from_u32(code);
    }
    if body.eq_ignore_ascii_case("colon") {
        Some(':')
    } else if body.eq_ignore_ascii_case("tab") {
        Some('\t')
    } else if body.eq_ignore_ascii_case("newline") {
        Some('\n')
    } else if body.eq_ignore_ascii_case("amp") {
        Some('&')
    } else if body.eq_ignore_ascii_case("quot") {
        Some('"')
    } else if body.eq_ignore_ascii_case("apos") {
        Some('\'')
    } else {
        None
    }
}

fn sanitize_inline_style(raw: &str) -> String {
    let mut out = String::new();
    for decl in raw.split(';') {
        let trimmed = decl.trim();
        if trimmed.is_empty() || has_dangerous_css(trimmed) {
            continue;
        }
        if out.is_empty() {
            out.reserve(raw.len());
        } else {
            out.push(';');
        }
        out.push_str(trimmed);
    }
    out
}

fn has_dangerous_css(raw: &str) -> bool {
    let decoded = decode_entities_for_scheme(raw);
    let mut compact = String::with_capacity(decoded.len());
    for c in decoded.chars() {
        if !c.is_control() && !c.is_ascii_whitespace() && c != '\\' {
            compact.push(c.to_ascii_lowercase());
        }
    }
    compact.contains("expression(")
        || compact.contains("url(")
        || compact.contains("@import")
        || compact.contains("javascript:")
        || compact.contains("vbscript:")
        || compact.contains("-moz-binding")
        || compact.contains("behavior:")
        || compact.contains("/*")
}

fn scan_tag_name_end(bytes: &[u8], start: usize) -> usize {
    let mut i = start;
    if !bytes.get(i).is_some_and(u8::is_ascii_alphabetic) {
        return start;
    }
    while i < bytes.len()
        && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'-' | b':' | b'_'))
    {
        i += 1;
    }
    i
}

pub(super) fn starts_with_tag_ci(bytes: &[u8], start: usize, tag: &[u8]) -> bool {
    let Some(slice) = bytes.get(start..start + tag.len()) else {
        return false;
    };
    if !slice.eq_ignore_ascii_case(tag) {
        return false;
    }
    match bytes.get(start + tag.len()) {
        None => true,
        Some(&b) => b.is_ascii_whitespace() || matches!(b, b'>' | b'/'),
    }
}

/// Scans for the end of an opening tag, opening quoted attribute values only after `=`
/// (with optional intervening ASCII whitespace) so stray quotes like `<p a">b">` cannot swallow
/// the closing `>`.
fn scan_tag_end(bytes: &[u8], mut i: usize, stop_at_lt: bool) -> Option<usize> {
    let mut quote: Option<u8> = None;
    let mut expect_val = false;
    while i < bytes.len() {
        let b = bytes[i];
        match quote {
            Some(q) if b == q => {
                quote = None;
                expect_val = false;
            }
            Some(_) => {}
            None if b == b'>' => return Some(i),
            None if stop_at_lt && b == b'<' => return Some(i),
            None if b == b'=' => expect_val = true,
            None if expect_val && (b == b'"' || b == b'\'') => {
                quote = Some(b);
                expect_val = false;
            }
            None if expect_val && b.is_ascii_whitespace() => {}
            None => expect_val = false,
        }
        i += 1;
    }
    None
}

/// HTML5 closing tags have no quoted attribute values; terminate at the very first `>` or `<`.
fn find_closing_tag_delim(bytes: &[u8], mut i: usize) -> Option<usize> {
    while i < bytes.len() {
        if bytes[i] == b'>' || bytes[i] == b'<' {
            return Some(i);
        }
        i += 1;
    }
    None
}

pub(super) fn find_tag_end(bytes: &[u8], i: usize) -> Option<usize> {
    scan_tag_end(bytes, i, false)
}

fn find_tag_end_stop_at_lt(bytes: &[u8], i: usize) -> Option<usize> {
    scan_tag_end(bytes, i, true)
}

pub(super) fn find_closing_tag_end_ci(bytes: &[u8], start: usize, tag: &[u8]) -> Option<usize> {
    find_closing_tag_span_ci(bytes, start, tag).map(|(_, end)| end)
}

pub(super) fn find_closing_tag_span_ci(
    bytes: &[u8],
    mut i: usize,
    tag: &[u8],
) -> Option<(usize, usize)> {
    while i + 2 + tag.len() <= bytes.len() {
        if bytes[i] == b'<' && bytes[i + 1] == b'/' {
            let name_end = scan_tag_name_end(bytes, i + 2);
            if name_end > i + 2
                && local_tag_name(&bytes[i + 2..name_end]).eq_ignore_ascii_case(tag)
                && bytes
                    .get(name_end)
                    .is_none_or(|&b| b.is_ascii_whitespace() || matches!(b, b'>' | b'/'))
            {
                let end = find_closing_tag_delim(bytes, name_end)?;
                if bytes[end] == b'>' {
                    return Some((i, end + 1));
                }
            }
        }
        i += 1;
    }
    None
}
