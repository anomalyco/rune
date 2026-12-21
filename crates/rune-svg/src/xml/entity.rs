//! Bounded XML entity & character reference decoding and DTD `<!ENTITY>` extraction.

use std::collections::HashMap;

use crate::limits::SvgError;

/// Maximum entity name length accepted in `&name;` references.
pub(crate) const MAX_ENTITY_NAME_LEN: usize = 256;
/// Maximum nested entity expansion depth.
pub(crate) const MAX_ENTITY_DEPTH: usize = 10;
/// Maximum entity expansions per expansion site.
pub(crate) const MAX_ENTITY_REFS_PER_SITE: usize = 255;

/// Parsed DTD entity table (`<!ENTITY name "val">` and `<!ENTITY % name "val">`).
///
/// Uses `std::collections::HashMap` (SipHash) because entity names come from untrusted SVG input.
#[derive(Default)]
pub(crate) struct EntityTable<'a> {
    pub(crate) map: HashMap<&'a [u8], &'a [u8]>,
}

impl<'a> EntityTable<'a> {
    pub(crate) fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    pub(crate) fn get(&self, name: &[u8]) -> Option<&'a [u8]> {
        self.map.get(name).copied()
    }
}

/// Scans a `<!DOCTYPE ...>` declaration starting right after `<!DOCTYPE`, populating `entities`
/// with internal subset `<!ENTITY ...>` declarations and returning the byte offset after `>`.
pub(crate) fn scan_doctype<'a>(
    b: &'a [u8],
    mut i: usize,
    entities: &mut EntityTable<'a>,
) -> Result<usize, SvgError> {
    let mut quote = 0u8;
    let mut in_subset = false;
    while i < b.len() {
        let c = b[i];
        if quote != 0 {
            i += 1;
            if c == quote {
                quote = 0;
            }
            continue;
        }
        if c == b'"' || c == b'\'' {
            quote = c;
            i += 1;
            continue;
        }
        if !in_subset {
            if c == b'[' {
                in_subset = true;
                i += 1;
            } else if c == b'>' {
                return Ok(i + 1);
            } else {
                i += 1;
            }
            continue;
        }
        // Inside internal DTD subset `[...]`.
        if c == b']' {
            in_subset = false;
            i += 1;
            continue;
        }
        if b[i..].starts_with(b"<!--") {
            i += 4;
            let Some(end) = find_bytes(&b[i..], b"-->") else {
                return Err(SvgError::new("SVG: unterminated XML comment in DOCTYPE"));
            };
            i += end + 3;
            continue;
        }
        if b[i..].starts_with(b"<!ENTITY")
            && b.get(i + 8).is_some_and(|&ch| ch.is_ascii_whitespace())
        {
            i = parse_entity_decl(b, i + 8, entities)?;
            continue;
        }
        if b[i..].starts_with(b"<!") {
            i = skip_markup_decl(b, i + 2);
            continue;
        }
        i += 1;
    }
    Err(SvgError::new("SVG: unterminated DOCTYPE declaration"))
}

fn parse_entity_decl<'a>(
    b: &'a [u8],
    mut i: usize,
    entities: &mut EntityTable<'a>,
) -> Result<usize, SvgError> {
    i = skip_ws(b, i);
    // Optional parameter entity marker `%`.
    if b.get(i) == Some(&b'%') && b.get(i + 1).is_some_and(|&c| c.is_ascii_whitespace()) {
        i = skip_ws(b, i + 1);
    }
    let name_start = i;
    while i < b.len() && is_name_byte(b[i]) {
        i += 1;
    }
    let name = &b[name_start..i];
    i = skip_ws(b, i);
    let val = if let Some(&q) = b.get(i).filter(|&&c| c == b'"' || c == b'\'') {
        i += 1;
        let vstart = i;
        while i < b.len() && b[i] != q {
            i += 1;
        }
        if i >= b.len() {
            return Err(SvgError::new("SVG: unterminated ENTITY value"));
        }
        let v = &b[vstart..i];
        i += 1;
        Some(v)
    } else {
        None
    };
    // Skip to closing `>` of `<!ENTITY ...>`.
    let mut quote = 0u8;
    while i < b.len() {
        let c = b[i];
        i += 1;
        if quote != 0 {
            if c == quote {
                quote = 0;
            }
        } else if c == b'"' || c == b'\'' {
            quote = c;
        } else if c == b'>' {
            break;
        }
    }
    if !name.is_empty()
        && let Some(v) = val
    {
        // First entity declaration wins in XML 1.0.
        entities.map.entry(name).or_insert(v);
    }
    Ok(i)
}

fn skip_markup_decl(b: &[u8], mut i: usize) -> usize {
    let mut quote = 0u8;
    while i < b.len() {
        let c = b[i];
        i += 1;
        if quote != 0 {
            if c == quote {
                quote = 0;
            }
        } else if c == b'"' || c == b'\'' {
            quote = c;
        } else if c == b'>' {
            break;
        }
    }
    i
}

/// Decodes XML predefined entities, numeric character references, and bounded DTD entities
/// inside an attribute value or text chunk.
pub(crate) fn decode_xml_text(
    raw: &str,
    entities: &EntityTable<'_>,
    max_bytes: usize,
    expanded_bytes: &mut usize,
) -> Result<String, SvgError> {
    if !raw.as_bytes().contains(&b'&') {
        return Ok(raw.to_string());
    }
    let mut out = String::with_capacity(raw.len());
    let mut frames: Vec<(&[u8], usize)> = vec![(raw.as_bytes(), 0)];
    let mut refs_used = 0usize;

    while let Some((src, mut pos)) = frames.pop() {
        while pos < src.len() {
            let Some(rel) = src[pos..].iter().position(|&c| c == b'&') else {
                let tail = std::str::from_utf8(&src[pos..])
                    .map_err(|_| SvgError::new("SVG is not UTF-8"))?;
                out.push_str(tail);
                break;
            };
            if rel > 0 {
                let chunk = std::str::from_utf8(&src[pos..pos + rel])
                    .map_err(|_| SvgError::new("SVG is not UTF-8"))?;
                out.push_str(chunk);
            }
            pos += rel;
            let semi = src[pos + 1..].iter().position(|&c| c == b';');
            let Some(semi_rel) = semi else {
                return Err(SvgError::new("SVG: unterminated XML entity reference"));
            };
            let name = &src[pos + 1..pos + 1 + semi_rel];
            let after = pos + 2 + semi_rel;
            if name.is_empty() {
                return Err(SvgError::new("SVG: empty XML entity reference"));
            }
            if name[0] == b'#' {
                let ch = decode_char_ref(&name[1..])?;
                out.push(ch);
                pos = after;
                continue;
            }
            if name.len() > MAX_ENTITY_NAME_LEN {
                return Err(SvgError::new("SVG: XML entity name exceeds maximum length"));
            }
            if let Some(ch) = decode_predefined(name) {
                out.push(ch);
                pos = after;
                continue;
            }
            if let Some(val) = entities.get(name) {
                if frames.len() >= MAX_ENTITY_DEPTH || refs_used >= MAX_ENTITY_REFS_PER_SITE {
                    return Err(SvgError::new("SVG exceeds maximum entity expansion depth"));
                }
                *expanded_bytes = expanded_bytes.saturating_add(val.len());
                if *expanded_bytes > max_bytes || out.len().saturating_add(val.len()) > max_bytes {
                    return Err(SvgError::new("SVG exceeds maximum expanded byte budget"));
                }
                refs_used += 1;
                frames.push((src, after));
                frames.push((val, 0));
                break;
            }
            return Err(SvgError::new("SVG: unknown XML entity reference"));
        }
    }
    Ok(out)
}

/// Parses an `&name;` reference starting at `b[pos] == b'&'` in markup context.
/// Returns `Ok(Some((name, after)))` for general entity refs, `Ok(None)` for char/predefined refs,
/// and `Err` for overlong entity names or unterminated refs.
pub(crate) fn parse_markup_entity_ref(
    b: &[u8],
    pos: usize,
) -> Result<Option<(&[u8], usize)>, SvgError> {
    let mut i = pos + 1;
    if i >= b.len() {
        return Err(SvgError::new("SVG: unterminated XML entity reference"));
    }
    if b[i] == b'#' {
        while i < b.len() && b[i] != b';' && i - pos <= 16 {
            i += 1;
        }
        return Ok(None);
    }
    let start = i;
    while i < b.len() && is_name_byte(b[i]) {
        i += 1;
        if i - start > MAX_ENTITY_NAME_LEN {
            return Err(SvgError::new("SVG: XML entity name exceeds maximum length"));
        }
    }
    if i < b.len() && b[i] == b';' && i > start {
        let name = &b[start..i];
        if decode_predefined(name).is_some() {
            return Ok(None);
        }
        return Ok(Some((name, i + 1)));
    }
    Ok(None)
}

#[inline]
fn decode_predefined(name: &[u8]) -> Option<char> {
    match name {
        b"amp" => Some('&'),
        b"lt" => Some('<'),
        b"gt" => Some('>'),
        b"quot" => Some('"'),
        b"apos" => Some('\''),
        _ => None,
    }
}

fn decode_char_ref(body: &[u8]) -> Result<char, SvgError> {
    if body.is_empty() {
        return Err(SvgError::new("SVG: empty numeric character reference"));
    }
    let (radix, digits) = if body[0] == b'x' || body[0] == b'X' {
        (16, &body[1..])
    } else {
        (10, body)
    };
    if digits.is_empty() || digits.len() > 8 {
        return Err(SvgError::new("SVG: invalid numeric character reference"));
    }
    let s = std::str::from_utf8(digits)
        .map_err(|_| SvgError::new("SVG: invalid numeric character reference"))?;
    let code = u32::from_str_radix(s, radix)
        .map_err(|_| SvgError::new("SVG: invalid numeric character reference"))?;
    char::from_u32(code)
        .filter(|&c| c != '\0')
        .ok_or_else(|| SvgError::new("SVG: invalid Unicode code point in character reference"))
}

#[inline]
pub(crate) fn skip_ws(b: &[u8], mut i: usize) -> usize {
    while i < b.len() && b[i].is_ascii_whitespace() {
        i += 1;
    }
    i
}

#[inline]
pub(crate) fn is_name_byte(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.' | b':') || c >= 0x80
}

#[inline]
pub(crate) fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    let first = needle[0];
    let mut i = 0;
    let last = haystack.len() - needle.len();
    while i <= last {
        if let Some(rel) = haystack[i..=last].iter().position(|&b| b == first) {
            let pos = i + rel;
            if &haystack[pos..pos + needle.len()] == needle {
                return Some(pos);
            }
            i = pos + 1;
        } else {
            break;
        }
    }
    None
}