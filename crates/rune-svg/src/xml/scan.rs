//! Zero-recursion pull-style XML tokenizer for SVG documents with bounded entity expansion.

use std::borrow::Cow;

use crate::limits::SvgError;

use super::entity::{
    EntityTable, MAX_ENTITY_DEPTH, MAX_ENTITY_REFS_PER_SITE, decode_xml_text, find_byte,
    find_byte2, find_bytes, is_name_byte, parse_markup_entity_ref, scan_doctype, skip_ws,
};

/// A raw XML attribute parsed from an opening tag, borrowing from the input when unescaped.
#[derive(Clone, Debug)]
pub(crate) struct RawAttr<'a> {
    pub(crate) prefix: &'a str,
    pub(crate) local: &'a str,
    pub(crate) value: Cow<'a, str>,
}

/// Tokens yielded iteratively by [`XmlScanner`].
pub(crate) enum XmlToken<'a> {
    /// Opening (or self-closing) tag; raw attributes are written into the scratch buffer passed
    /// to [`XmlScanner::next_token`].
    OpenTag {
        prefix: &'a str,
        local: &'a str,
        self_closing: bool,
    },
    CloseTag {
        prefix: &'a str,
        local: &'a str,
    },
    Text(Cow<'a, str>),
}

/// Iterative pull tokenizer with explicit entity expansion frame stack (zero call-stack recursion).
pub(crate) struct XmlScanner<'a> {
    frames: Vec<(&'a str, usize)>,
    entities: EntityTable<'a>,
    max_bytes: usize,
    expanded_bytes: usize,
    entity_refs_at_site: usize,
}

impl<'a> XmlScanner<'a> {
    /// Creates a scanner over `input` (callers strip any single leading UTF-8 BOM first).
    pub(crate) fn new(input: &'a str, max_bytes: usize) -> Self {
        Self {
            frames: vec![(input, 0)],
            entities: EntityTable::default(),
            max_bytes,
            expanded_bytes: 0,
            entity_refs_at_site: 0,
        }
    }

    /// Returns the next XML token, or `Ok(None)` at EOF.
    ///
    /// For [`XmlToken::OpenTag`], clears and populates `raw_attrs` in place so callers reuse one
    /// scratch buffer across tags.
    pub(crate) fn next_token(
        &mut self,
        raw_attrs: &mut Vec<RawAttr<'a>>,
    ) -> Result<Option<XmlToken<'a>>, SvgError> {
        'tokens: loop {
            let Some((src, pos)) = self.frames.pop() else {
                return Ok(None);
            };
            let bytes = src.as_bytes();
            if self.frames.is_empty() {
                self.entity_refs_at_site = 0;
            }
            if pos >= bytes.len() {
                continue;
            }

            if bytes[pos] == b'<' {
                if bytes[pos..].starts_with(b"<!--") {
                    let Some(end) = find_bytes(&bytes[pos + 4..], b"-->") else {
                        return Err(SvgError::new("SVG: unterminated XML comment"));
                    };
                    self.frames.push((src, pos + 4 + end + 3));
                    continue;
                }
                if bytes[pos..].starts_with(b"<![CDATA[") {
                    let start = pos + 9;
                    let Some(end) = find_bytes(&bytes[start..], b"]]>") else {
                        return Err(SvgError::new("SVG: unterminated CDATA section"));
                    };
                    let text = &src[start..start + end];
                    self.frames.push((src, start + end + 3));
                    return Ok(Some(XmlToken::Text(Cow::Borrowed(text))));
                }
                if bytes[pos..].starts_with(b"<?") {
                    let Some(end) = find_bytes(&bytes[pos + 2..], b"?>") else {
                        return Err(SvgError::new("SVG: unterminated processing instruction"));
                    };
                    self.frames.push((src, pos + 2 + end + 2));
                    continue;
                }
                if bytes[pos..].starts_with(b"<!DOCTYPE") && self.frames.is_empty() {
                    let next = scan_doctype(src, pos + 9, &mut self.entities)?;
                    self.frames.push((src, next));
                    continue;
                }
                if bytes[pos..].starts_with(b"<!") {
                    let Some(end) = find_byte(&bytes[pos + 2..], b'>') else {
                        return Err(SvgError::new("SVG: unterminated XML declaration"));
                    };
                    self.frames.push((src, pos + 2 + end + 1));
                    continue;
                }
                if bytes[pos..].starts_with(b"</") {
                    let (prefix, local, next) = parse_close_tag(src, pos + 2)?;
                    self.frames.push((src, next));
                    return Ok(Some(XmlToken::CloseTag { prefix, local }));
                }
                let (prefix, local, self_closing, next) = parse_open_tag(
                    src,
                    pos + 1,
                    &self.entities,
                    self.max_bytes,
                    &mut self.expanded_bytes,
                    raw_attrs,
                )?;
                self.frames.push((src, next));
                return Ok(Some(XmlToken::OpenTag {
                    prefix,
                    local,
                    self_closing,
                }));
            }

            // Text content (may contain `&entity;` that expands into markup if defined in DTD!).
            // When DTD entities exist, stop at the first `<` or `&` so resuming after expansion
            // stays strictly `O(N)` instead of re-scanning to `<` on each entity reference.
            let start = pos;
            let (text_end, saw_amp) = if self.entities.is_empty() {
                let (rel_end, saw_amp) = find_byte2(&bytes[start..], b'<', b'&');
                (start + rel_end, saw_amp)
            } else {
                let mut scan = start;
                let mut saw_amp = false;
                loop {
                    let hit = scan + find_lt_or_amp(&bytes[scan..]);
                    if hit >= bytes.len() || bytes[hit] == b'<' {
                        break (hit, saw_amp);
                    }
                    if let Some((name, after)) = parse_markup_entity_ref(bytes, hit)?
                        && let Some(val) = self.entities.get(name)
                    {
                        if self.frames.len() >= MAX_ENTITY_DEPTH
                            || self.entity_refs_at_site >= MAX_ENTITY_REFS_PER_SITE
                        {
                            return Err(SvgError::new(
                                "SVG exceeds maximum entity expansion depth",
                            ));
                        }
                        self.expanded_bytes = self.expanded_bytes.saturating_add(val.len());
                        if self.expanded_bytes > self.max_bytes {
                            return Err(SvgError::new(
                                "SVG exceeds maximum expanded byte budget",
                            ));
                        }
                        self.entity_refs_at_site += 1;
                        self.frames.push((src, after));
                        self.frames.push((val, 0));
                        if hit > start {
                            let decoded = decode_text_cow(
                                &src[start..hit],
                                saw_amp,
                                &self.entities,
                                self.max_bytes,
                                &mut self.expanded_bytes,
                            )?;
                            return Ok(Some(XmlToken::Text(decoded)));
                        }
                        // Restart loop from expanded entity frame.
                        continue 'tokens;
                    }
                    saw_amp = true;
                    scan = hit + 1;
                }
            };
            self.frames.push((src, text_end));
            let decoded = decode_text_cow(
                &src[start..text_end],
                saw_amp,
                &self.entities,
                self.max_bytes,
                &mut self.expanded_bytes,
            )?;
            return Ok(Some(XmlToken::Text(decoded)));
        }
    }
}

/// Returns the offset of the first `b'<'` or `b'&'` in `bytes` (or `bytes.len()` when absent),
/// scanning 8 bytes per word iteration without scanning past either delimiter.
#[inline]
fn find_lt_or_amp(bytes: &[u8]) -> usize {
    const LO: u64 = 0x0101_0101_0101_0101;
    const HI: u64 = 0x8080_8080_8080_8080;
    const LO7: u64 = 0x7f7f_7f7f_7f7f_7f7f;
    let (chunks, tail) = bytes.as_chunks::<8>();
    for (idx, chunk) in chunks.iter().enumerate() {
        let w = u64::from_le_bytes(*chunk);
        let xl = w ^ ((b'<' as u64) * LO);
        let xa = w ^ ((b'&' as u64) * LO);
        let ml = !((xl & LO7).wrapping_add(LO7) | xl);
        let ma = !((xa & LO7).wrapping_add(LO7) | xa);
        let mask = (ml | ma) & HI;
        if mask != 0 {
            return idx * 8 + (mask.trailing_zeros() >> 3) as usize;
        }
    }
    let base = chunks.len() * 8;
    for (idx, &b) in tail.iter().enumerate() {
        if b == b'<' || b == b'&' {
            return base + idx;
        }
    }
    bytes.len()
}

#[inline]
fn decode_text_cow<'a>(
    raw: &'a str,
    saw_amp: bool,
    entities: &EntityTable<'_>,
    max_bytes: usize,
    expanded_bytes: &mut usize,
) -> Result<Cow<'a, str>, SvgError> {
    if !saw_amp {
        return Ok(Cow::Borrowed(raw));
    }
    decode_xml_text(raw, entities, max_bytes, expanded_bytes).map(Cow::Owned)
}

fn split_qname(qname: &str) -> (&str, &str) {
    qname.split_once(':').unwrap_or(("", qname))
}

fn parse_close_tag(src: &str, mut pos: usize) -> Result<(&str, &str, usize), SvgError> {
    let bytes = src.as_bytes();
    pos = skip_ws(bytes, pos);
    let name_start = pos;
    while pos < bytes.len() && is_name_byte(bytes[pos]) {
        pos += 1;
    }
    if pos == name_start {
        return Err(SvgError::new("SVG: malformed closing tag"));
    }
    let qname = &src[name_start..pos];
    pos = skip_ws(bytes, pos);
    if bytes.get(pos) != Some(&b'>') {
        return Err(SvgError::new("SVG: malformed closing tag"));
    }
    let (prefix, local) = split_qname(qname);
    Ok((prefix, local, pos + 1))
}

fn parse_open_tag<'a>(
    src: &'a str,
    mut pos: usize,
    entities: &EntityTable<'_>,
    max_bytes: usize,
    expanded_bytes: &mut usize,
    attrs: &mut Vec<RawAttr<'a>>,
) -> Result<(&'a str, &'a str, bool, usize), SvgError> {
    let bytes = src.as_bytes();
    attrs.clear();
    let name_start = pos;
    while pos < bytes.len() && is_name_byte(bytes[pos]) {
        pos += 1;
    }
    if pos == name_start {
        return Err(SvgError::new("SVG: malformed opening tag"));
    }
    let (prefix, local) = split_qname(&src[name_start..pos]);

    loop {
        pos = skip_ws(bytes, pos);
        if pos >= bytes.len() {
            return Err(SvgError::new("SVG: unterminated opening tag"));
        }
        if bytes[pos] == b'>' {
            return Ok((prefix, local, false, pos + 1));
        }
        if bytes[pos..].starts_with(b"/>") {
            return Ok((prefix, local, true, pos + 2));
        }
        let attr_start = pos;
        while pos < bytes.len() && is_name_byte(bytes[pos]) {
            pos += 1;
        }
        if pos == attr_start {
            return Err(SvgError::new("SVG: malformed attribute name"));
        }
        let attr_qname = &src[attr_start..pos];
        pos = skip_ws(bytes, pos);
        if bytes.get(pos) != Some(&b'=') {
            return Err(SvgError::new("SVG: expected '=' after attribute name"));
        }
        pos = skip_ws(bytes, pos + 1);
        let Some(&quote) = bytes.get(pos).filter(|&&c| c == b'"' || c == b'\'') else {
            return Err(SvgError::new("SVG: expected quoted attribute value"));
        };
        pos += 1;
        let val_start = pos;
        let (rel_end, saw_amp) = find_byte2(&bytes[val_start..], quote, b'&');
        pos = val_start + rel_end;
        if pos >= bytes.len() {
            return Err(SvgError::new("SVG: unterminated attribute value"));
        }
        let raw_val = &src[val_start..pos];
        pos += 1;
        let decoded = decode_text_cow(raw_val, saw_amp, entities, max_bytes, expanded_bytes)?;
        let (ap, al) = split_qname(attr_qname);
        attrs.push(RawAttr {
            prefix: ap,
            local: al,
            value: decoded,
        });
    }
}

#[cfg(test)]
#[path = "scan_tests.rs"]
mod scan_tests;