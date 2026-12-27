//! URL-scheme, entity-decoding, and inline-CSS danger checks for the HTML sanitizer.

use std::borrow::Cow;

/// Returns the local XML/HTML attribute name after any namespace prefix
/// (e.g. `xlink:href` or `x:href` -> `href`).
pub(super) fn local_attr_name(name: &str) -> &str {
    name.rsplit(':').next().unwrap_or(name)
}

pub(super) fn is_url_attr(name: &str) -> bool {
    let local = local_attr_name(name);
    [
        "href",
        "src",
        "action",
        "poster",
        "background",
        "data",
        "cite",
    ]
    .iter()
    .any(|cand| local.eq_ignore_ascii_case(cand))
}

pub(super) fn is_srcset_attr(name: &str) -> bool {
    let local = local_attr_name(name);
    local.eq_ignore_ascii_case("srcset") || local.eq_ignore_ascii_case("imagesrcset")
}

/// Returns `true` if any candidate URL in an HTML `srcset` / `imagesrcset` attribute uses a
/// dangerous URL scheme (`javascript:`, `vbscript:`, `data:`).
pub(super) fn has_dangerous_srcset(raw: &str) -> bool {
    let decoded = decode_entities_for_scheme(raw);
    let mut rest = decoded.as_ref();
    while !rest.is_empty() {
        rest = rest.trim_start_matches(|c: char| c.is_ascii_whitespace() || c == ',');
        if rest.is_empty() {
            break;
        }
        let url_end = rest
            .find(|c: char| c.is_ascii_whitespace() || c == ',')
            .unwrap_or(rest.len());
        if is_dangerous_url(&rest[..url_end]) {
            return true;
        }
        rest = &rest[url_end..];
        if let Some(comma) = rest.find(',') {
            rest = &rest[comma + 1..];
        } else {
            break;
        }
    }
    false
}

pub(super) fn is_dangerous_url(raw: &str) -> bool {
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
    // Parse numeric character references (with or without a trailing `;`) before the named-entity
    // length cap so arbitrarily many leading zeros (e.g. `&#000000000106;`) cannot bypass checks.
    if let Some(num) = after_amp.strip_prefix('#') {
        let (digits, prefix_len, radix, is_digit): (&str, usize, u32, fn(&u8) -> bool) =
            if let Some(hex) = num.strip_prefix('x').or_else(|| num.strip_prefix('X')) {
                (hex, 2, 16, u8::is_ascii_hexdigit)
            } else {
                (num, 1, 10, u8::is_ascii_digit)
            };
        let len = digits.bytes().take_while(is_digit).count();
        if len == 0 {
            return None;
        }
        let sig = digits[..len].trim_start_matches('0');
        let max_sig = if radix == 16 { 6 } else { 7 };
        let ch = if sig.is_empty() {
            '\0'
        } else if sig.len() > max_sig {
            char::REPLACEMENT_CHARACTER
        } else {
            u32::from_str_radix(sig, radix)
                .ok()
                .and_then(char::from_u32)
                .unwrap_or(char::REPLACEMENT_CHARACTER)
        };
        let semi = usize::from(digits.as_bytes().get(len) == Some(&b';'));
        return Some((ch, prefix_len + len + semi));
    }
    if let Some(semi_rel) = after_amp.as_bytes().iter().take(13).position(|&b| b == b';')
        && let Some(ch) = decode_named_entity(&after_amp[..semi_rel])
    {
        return Some((ch, semi_rel + 1));
    }
    None
}

fn decode_named_entity(body: &str) -> Option<char> {
    [
        ("colon", ':'),
        ("tab", '\t'),
        ("newline", '\n'),
        ("lpar", '('),
        ("rpar", ')'),
        ("sol", '/'),
        ("bsol", '\\'),
        ("amp", '&'),
        ("lt", '<'),
        ("gt", '>'),
        ("quot", '"'),
        ("apos", '\''),
        ("nbsp", ' '),
        ("num", '#'),
        ("period", '.'),
        ("commat", '@'),
        ("semi", ';'),
        ("comma", ','),
    ]
    .iter()
    .find_map(|&(name, ch)| body.eq_ignore_ascii_case(name).then_some(ch))
}

/// If `after_amp` begins with an HTML numeric or named character reference terminated by `;`,
/// returns the byte length through that `;`.
fn entity_end_with_semi(after_amp: &str) -> Option<usize> {
    let bytes = after_amp.as_bytes();
    let len = if let Some(rest) = bytes.strip_prefix(b"#") {
        let (prefix, digits, is_digit): (usize, &[u8], fn(&u8) -> bool) =
            if let Some(hex) = rest.strip_prefix(b"x").or_else(|| rest.strip_prefix(b"X")) {
                (2, hex, u8::is_ascii_hexdigit)
            } else {
                (1, rest, u8::is_ascii_digit)
            };
        let n = digits.iter().take_while(|b| is_digit(b)).count();
        (n > 0).then_some(prefix + n)?
    } else {
        let n = bytes
            .iter()
            .take_while(|b| b.is_ascii_alphanumeric())
            .count();
        (n > 0).then_some(n)?
    };
    (bytes.get(len) == Some(&b';')).then_some(len + 1)
}

pub(super) fn sanitize_inline_style(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = String::new();
    let mut start = 0;
    let mut i = 0;
    let mut push_decl = |slice: &str| {
        let trimmed = slice.trim();
        if trimmed.is_empty() || has_dangerous_css(trimmed) {
            return;
        }
        if out.is_empty() {
            out.reserve(raw.len());
        } else {
            out.push(';');
        }
        out.push_str(trimmed);
    };
    while i < bytes.len() {
        if bytes[i] == b'&'
            && let Some(consumed) = entity_end_with_semi(&raw[i + 1..])
        {
            i += 1 + consumed;
            continue;
        }
        if bytes[i] == b';' {
            push_decl(&raw[start..i]);
            i += 1;
            start = i;
            continue;
        }
        i += 1;
    }
    push_decl(&raw[start..]);
    if !out.is_empty() && has_dangerous_css(&out) {
        return String::new();
    }
    out
}

pub(super) fn has_dangerous_css(raw: &str) -> bool {
    if raw.contains('\\') {
        return true;
    }
    let decoded = decode_entities_for_scheme(raw);
    let mut compact = String::with_capacity(decoded.len());
    for c in decoded.chars() {
        if c == '\\' || c == '<' {
            return true;
        }
        if !c.is_control() && !c.is_whitespace() {
            compact.push(c.to_ascii_lowercase());
        }
    }
    [
        "expression(",
        "url(",
        "image-set(",
        "@import",
        "javascript:",
        "vbscript:",
        "data:",
        "-moz-binding",
        "behavior:",
        "/*",
    ]
    .iter()
    .any(|p| compact.contains(p))
}

#[cfg(test)]
mod tests {
    use crate::{sanitize_html_fragment, validate_svg_still};

    #[test]
    fn leading_zero_numeric_entities_cannot_bypass_sanitizers() {
        for href in [
            "&#000000000106;avascript:void(0)",
            "&#000000000106avascript:void(0)",
            "&#x0000000006a;avascript:void(0)",
            "&#X0000000006A;avascript:void(0)",
        ] {
            let html = format!(r#"<a href="{href}">click</a>"#);
            let out = sanitize_html_fragment(&html);
            assert!(!out.contains("avascript"), "bypassed HTML sanitizer: {out}");
            let svg = format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg"><a href="{href}"><rect width="10" height="10"/></a></svg>"#
            );
            assert!(validate_svg_still(svg.as_bytes()).is_err(), "bypassed SVG check: {href}");
        }
        let css = r#"<div style="background:&#000000000117;rl(https://example.invalid/x)">x</div>"#;
        let out_css = sanitize_html_fragment(css);
        assert!(!out_css.contains("rl("), "bypassed CSS sanitizer: {out_css}");
        let css_hex = r#"<div style="background:&#x00000000075;rl(https://example.invalid/x)">x</div>"#;
        assert!(!sanitize_html_fragment(css_hex).contains("rl("));
        let overflow = r#"<a href="https://example.invalid/?q=&#99999999999999999999;">ok</a>"#;
        assert!(sanitize_html_fragment(overflow).contains("href="));
    }
}
