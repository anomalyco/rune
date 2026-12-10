//! URL-scheme, entity-decoding, and inline-CSS danger checks for the HTML sanitizer.

use std::borrow::Cow;

pub(super) fn is_url_attr(name: &str) -> bool {
    [
        "href",
        "src",
        "xlink:href",
        "action",
        "poster",
        "background",
        "data",
        "cite",
    ]
    .iter()
    .any(|cand| name.eq_ignore_ascii_case(cand))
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
    if let Some(semi_rel) = after_amp.find(';')
        && semi_rel <= 12
        && let Some(ch) = decode_one_entity(&after_amp[..semi_rel])
    {
        return Some((ch, semi_rel + 1));
    }
    // Also handle semicolon-less numeric HTML5 character references (e.g. `&#106avascript:`).
    let (rest, prefix_len, radix, is_digit): (&str, usize, u32, fn(&u8) -> bool) = if let Some(r) =
        after_amp
            .strip_prefix("#x")
            .or_else(|| after_amp.strip_prefix("#X"))
    {
        (r, 2, 16, u8::is_ascii_hexdigit)
    } else {
        (after_amp.strip_prefix('#')?, 1, 10, u8::is_ascii_digit)
    };
    let len = rest.bytes().take(8).take_while(is_digit).count();
    (len > 0)
        .then(|| {
            u32::from_str_radix(&rest[..len], radix)
                .ok()
                .and_then(char::from_u32)
        })
        .flatten()
        .map(|ch| (ch, prefix_len + len))
}

fn decode_one_entity(body: &str) -> Option<char> {
    if let Some(hex) = body.strip_prefix("#x").or_else(|| body.strip_prefix("#X")) {
        return u32::from_str_radix(hex, 16).ok().and_then(char::from_u32);
    }
    if let Some(dec) = body.strip_prefix('#') {
        return dec.parse::<u32>().ok().and_then(char::from_u32);
    }
    [
        ("colon", ':'),
        ("tab", '\t'),
        ("newline", '\n'),
        ("amp", '&'),
        ("quot", '"'),
        ("apos", '\''),
    ]
    .iter()
    .find_map(|&(name, ch)| body.eq_ignore_ascii_case(name).then_some(ch))
}

pub(super) fn sanitize_inline_style(raw: &str) -> String {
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

pub(super) fn has_dangerous_css(raw: &str) -> bool {
    let decoded = decode_entities_for_scheme(raw);
    let mut compact = String::with_capacity(decoded.len());
    for c in decoded.chars() {
        if !c.is_control() && !c.is_ascii_whitespace() && c != '\\' {
            compact.push(c.to_ascii_lowercase());
        }
    }
    [
        "expression(",
        "url(",
        "@import",
        "javascript:",
        "vbscript:",
        "-moz-binding",
        "behavior:",
        "/*",
    ]
    .iter()
    .any(|p| compact.contains(p))
}
