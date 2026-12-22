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
    pub(crate) map: HashMap<&'a [u8], &'a str>,
}

impl<'a> EntityTable<'a> {
    pub(crate) fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    pub(crate) fn get(&self, name: &[u8]) -> Option<&'a str> {
        self.map.get(name).copied()
    }
}

/// Scans a `<!DOCTYPE ...>` declaration starting right after `<!DOCTYPE`, populating `entities`
/// with internal subset `<!ENTITY ...>` declarations and returning the byte offset after `>`.
pub(crate) fn scan_doctype<'a>(
    src: &'a str,
    mut i: usize,
    entities: &mut EntityTable<'a>,
) -> Result<usize, SvgError> {
    let b = src.as_bytes();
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
            i = parse_entity_decl(src, i + 8, entities)?;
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
    src: &'a str,
    mut i: usize,
    entities: &mut EntityTable<'a>,
) -> Result<usize, SvgError> {
    let b = src.as_bytes();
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
        let Some(rel) = find_byte(&b[i..], q) else {
            return Err(SvgError::new("SVG: unterminated ENTITY value"));
        };
        i += rel;
        let v = &src[vstart..i];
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
    let Some(first_amp) = find_byte(raw.as_bytes(), b'&') else {
        return Ok(raw.to_string());
    };
    let mut out = String::with_capacity(raw.len());
    out.push_str(&raw[..first_amp]);
    let mut frames: Vec<(&str, usize)> = vec![(raw, first_amp)];
    let mut refs_used = 0usize;

    while let Some((src, mut pos)) = frames.pop() {
        let bytes = src.as_bytes();
        while pos < bytes.len() {
            let Some(rel) = find_byte(&bytes[pos..], b'&') else {
                out.push_str(&src[pos..]);
                break;
            };
            if rel > 0 {
                out.push_str(&src[pos..pos + rel]);
            }
            pos += rel;
            let Some(semi_rel) = find_byte(&bytes[pos + 1..], b';') else {
                return Err(SvgError::new("SVG: unterminated XML entity reference"));
            };
            let name = &bytes[pos + 1..pos + 1 + semi_rel];
            let after = pos + 2 + semi_rel;
            if name.is_empty() {
                return Err(SvgError::new("SVG: empty XML entity reference"));
            }
            if name[0] == b'#' {
                let ch = decode_char_ref(&src[pos + 2..pos + 1 + semi_rel])?;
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

fn decode_char_ref(body: &str) -> Result<char, SvgError> {
    if body.is_empty() {
        return Err(SvgError::new("SVG: empty numeric character reference"));
    }
    let (radix, digits) = if let Some(hex) = body.strip_prefix(['x', 'X']) {
        (16, hex)
    } else {
        (10, body)
    };
    if digits.is_empty() || digits.len() > 8 {
        return Err(SvgError::new("SVG: invalid numeric character reference"));
    }
    let code = u32::from_str_radix(digits, radix)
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

const SWAR_LO: u64 = 0x0101_0101_0101_0101;
const SWAR_HI: u64 = 0x8080_8080_8080_8080;
const SWAR_LO7: u64 = 0x7f7f_7f7f_7f7f_7f7f;

/// Sets bit 7 of each byte lane iff that lane equals `b` (no cross-lane carry).
#[inline]
const fn eq_byte(w: u64, b: u8) -> u64 {
    let x = w ^ ((b as u64) * SWAR_LO);
    !((x & SWAR_LO7).wrapping_add(SWAR_LO7) | x) & SWAR_HI
}

/// Returns the index of the first `needle` byte in `bytes`, scanning 8 bytes per word iteration.
#[inline]
pub(crate) fn find_byte(bytes: &[u8], needle: u8) -> Option<usize> {
    let (chunks, tail) = bytes.as_chunks::<8>();
    for (idx, chunk) in chunks.iter().enumerate() {
        let mask = eq_byte(u64::from_le_bytes(*chunk), needle);
        if mask != 0 {
            return Some(idx * 8 + (mask.trailing_zeros() >> 3) as usize);
        }
    }
    let base = chunks.len() * 8;
    tail.iter().position(|&b| b == needle).map(|idx| base + idx)
}

/// Scans `bytes` 8 bytes per word iteration to the first `stop` byte (or `bytes.len()` when
/// absent), returning `(end_offset, saw_mark)` where `saw_mark` is `true` iff `mark` appears
/// strictly before `end_offset`.
#[inline]
pub(crate) fn find_byte2(bytes: &[u8], stop: u8, mark: u8) -> (usize, bool) {
    let (chunks, tail) = bytes.as_chunks::<8>();
    let mut saw_mark = false;
    for (idx, chunk) in chunks.iter().enumerate() {
        let w = u64::from_le_bytes(*chunk);
        let stop_mask = eq_byte(w, stop);
        let mark_mask = eq_byte(w, mark);
        if (stop_mask | mark_mask) != 0 {
            if stop_mask != 0 {
                let mark_before =
                    mark_mask != 0 && mark_mask.trailing_zeros() < stop_mask.trailing_zeros();
                return (
                    idx * 8 + (stop_mask.trailing_zeros() >> 3) as usize,
                    saw_mark || mark_before,
                );
            }
            saw_mark = true;
        }
    }
    let base = chunks.len() * 8;
    for (idx, &b) in tail.iter().enumerate() {
        if b == stop {
            return (base + idx, saw_mark);
        }
        if b == mark {
            saw_mark = true;
        }
    }
    (bytes.len(), saw_mark)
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
        if let Some(rel) = find_byte(&haystack[i..=last], first) {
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